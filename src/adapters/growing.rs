//! Reading a large log that still grows. After each read, Palinex remembers
//! the place of the last user message and what it knew there. The next read
//! starts at that place, so a long session costs only its newest turn.
//!
//! The places are kept in memory. After a restart, the first change of a log
//! reads it completely, once.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use rusqlite::Connection;

use super::Earlier;

/// Smaller logs are read completely every time.
const LARGE_LOG: u64 = 1024 * 1024;
/// Logs to remember. A user has only a few live sessions at one time.
const MAX_LOGS: usize = 64;

/// The place in a log before a user message.
pub struct Checkpoint<S> {
    session: String,
    offset: u64,
    pub lines: usize,
    text: u64,
    /// What the reader knew.
    pub state: S,
    /// What the messages before this place add to the session.
    pub earlier: Earlier,
    /// Responses seen before this place, as hashes.
    pub seen: HashSet<u64>,
}

/// The checkpoints of the live logs.
#[derive(Default)]
pub struct GrowingLogs {
    pub claude: HashMap<PathBuf, Checkpoint<super::claude::LogState>>,
    pub codex: HashMap<PathBuf, Checkpoint<super::codex::LogState>>,
    pub t3_code: super::t3_code::LastRead,
}

impl GrowingLogs {
    pub fn trim(&mut self) {
        if self.claude.len() + self.codex.len() > MAX_LOGS {
            *self = Self::default();
        }
    }
}

pub fn hash(value: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

/// A hash of the start of the log and of the text just before `offset`.
/// Agents add lines or write a file again. Both a removed and an added line
/// move the text before `offset`, so this finds them without a complete read.
fn text_before(file: &mut File, offset: u64) -> std::io::Result<u64> {
    const START: u64 = 4 * 1024;
    const END: u64 = 64 * 1024;
    let mut hasher = DefaultHasher::new();
    for (from, to) in [(0, START.min(offset)), (offset.saturating_sub(END), offset)] {
        let mut part = Vec::new();
        file.seek(SeekFrom::Start(from))?;
        file.by_ref().take(to - from).read_to_end(&mut part)?;
        part.hash(&mut hasher);
    }
    Ok(hasher.finish())
}

impl<S> Checkpoint<S> {
    /// `None` when the log is small.
    pub fn new(
        path: &Path,
        session: &str,
        (offset, lines): (u64, usize),
        state: S,
        earlier: Earlier,
        seen: HashSet<u64>,
    ) -> Option<Self> {
        if offset < LARGE_LOG {
            return None;
        }
        Some(Self {
            session: session.to_string(),
            offset,
            lines,
            text: text_before(&mut File::open(path).ok()?, offset).ok()?,
            state,
            earlier,
            seen,
        })
    }

    /// The log from this place on. `None` when the log or the stored rows
    /// changed before it, so everything must be read again.
    pub fn open(&self, conn: &Connection, path: &Path) -> Option<File> {
        let mut file = File::open(path).ok()?;
        if file.metadata().ok()?.len() <= self.offset
            || text_before(&mut file, self.offset).ok()? != self.text
            || !self.earlier.is_stored(conn, &self.session)
        {
            return None;
        }
        file.seek(SeekFrom::Start(self.offset)).ok()?;
        Some(file)
    }

    pub fn offset(&self) -> u64 {
        self.offset
    }
}

/// The lines of a log, with the place of each one.
pub struct Lines<R> {
    reader: R,
    buffer: Vec<u8>,
    /// Where the next line starts.
    next: (u64, usize),
}

impl<R: BufRead> Lines<R> {
    pub fn new(reader: R, offset: u64, lines: usize) -> Self {
        Self {
            reader,
            buffer: Vec::new(),
            next: (offset, lines),
        }
    }

    /// The place and the JSON of the next line that has any.
    pub fn next_json(&mut self) -> Option<((u64, usize), serde_json::Value)> {
        loop {
            self.buffer.clear();
            let read = self.reader.read_until(b'\n', &mut self.buffer).ok()?;
            if read == 0 {
                return None;
            }
            let place = self.next;
            self.next = (place.0 + read as u64, place.1 + 1);
            if let Ok(json) = serde_json::from_slice(&self.buffer) {
                return Some((place, json));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::memory_db;
    use crate::adapters::{claude, codex, ScanSummary};
    use rusqlite::types::Value;
    use serde_json::json;

    /// Everything stored about the sessions, without row numbers.
    fn stored(conn: &Connection) -> Vec<String> {
        let mut rows = Vec::new();
        for table in [
            "sessions",
            "events",
            "tool_calls",
            "model_usage",
            "event_metadata",
            "session_intervention_metrics",
        ] {
            let mut names = conn
                .prepare("SELECT name FROM pragma_table_info(?1)")
                .unwrap();
            let names = names.query_map([table], |r| r.get::<_, String>(0)).unwrap();
            let columns: Vec<String> = names
                .map(Result::unwrap)
                .filter(|name| table == "sessions" || name != "id")
                .filter(|name| !["created_at", "updated_at"].contains(&&**name))
                .map(|name| match name.as_str() {
                    "event_id" => "(SELECT seq FROM events e WHERE e.id = event_id)".to_string(),
                    _ => name,
                })
                .collect();
            let mut select = conn
                .prepare(&format!("SELECT {} FROM {table}", columns.join(", ")))
                .unwrap();
            let mut of_table: Vec<String> = select
                .query_map([], |r| {
                    let values = (0..columns.len()).map(|i| r.get::<_, Value>(i));
                    Ok(format!(
                        "{table} {:?}",
                        values.collect::<rusqlite::Result<Vec<_>>>()?
                    ))
                })
                .unwrap()
                .map(Result::unwrap)
                .collect();
            of_table.sort();
            rows.extend(of_table);
        }
        let texts: i64 = conn
            .query_row("SELECT COUNT(*) FROM events_fts", [], |r| r.get(0))
            .unwrap();
        rows.push(format!("events_fts {texts}"));
        rows
    }

    fn temp_folder(name: &str) -> PathBuf {
        let folder =
            std::env::temp_dir().join(format!("palinex_growing_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    fn lines(values: Vec<serde_json::Value>) -> String {
        values.iter().map(|v| format!("{v}\n")).collect()
    }

    /// Each stage is the whole log at one moment. After each one, the read
    /// that continues must store the same as a complete read.
    fn check<S>(
        log: &Path,
        stages: &[String],
        continues: &[bool],
        index: impl Fn(&mut Connection, &mut Option<Checkpoint<S>>, &mut ScanSummary),
    ) {
        let mut conn = memory_db();
        let mut point = None;
        for (number, stage) in stages.iter().enumerate() {
            std::fs::write(log, stage).unwrap();
            let mut summary = ScanSummary::default();
            index(&mut conn, &mut point, &mut summary);
            assert!(summary.errors.is_empty(), "{:?}", summary.errors);
            assert_eq!(summary.changed.len(), 1, "stage {number}");
            let mut complete = memory_db();
            let mut all = ScanSummary::default();
            index(&mut complete, &mut None, &mut all);
            let (one, other) = (stored(&conn), stored(&complete));
            assert_eq!(one.len(), other.len(), "stage {number}");
            for (a, b) in one.iter().zip(&other) {
                assert_eq!(a, b, "stage {number}");
            }
            let continued = summary.events_indexed < all.events_indexed;
            assert_eq!(continued, continues[number], "stage {number}");
        }
    }

    #[test]
    fn a_growing_claude_log_reads_the_same_as_a_complete_one() {
        let time = |n: usize| format!("2026-01-02T10:{:02}:{:02}Z", n / 60, n % 60);
        let user = |n: usize, content: serde_json::Value| {
            json!({"type": "user", "sessionId": "s", "cwd": "/tmp/synthetic", "gitBranch": "main",
                   "timestamp": time(n), "message": {"role": "user", "content": content}})
        };
        let answer = |n: usize, id: &str, block: serde_json::Value| {
            json!({"type": "assistant", "sessionId": "s", "requestId": id, "timestamp": time(n),
                   "message": {"id": id, "role": "assistant", "model": "claude-sonnet-4",
                               "content": [block], "usage": {"input_tokens": 100, "output_tokens": n}}})
        };
        let text = |text: &str| json!({"type": "text", "text": text});
        let call = |id: &str| json!({"type": "tool_use", "id": id, "name": "Bash", "input": {"command": "make"}});
        let failed = |id: &str| json!([{"type": "tool_result", "tool_use_id": id, "is_error": true, "content": "Exit code 1"}]);

        let mut first = vec![user(0, json!("Fix the parser"))];
        first.push(answer(1, "m1", call("early")));
        for n in 0..600 {
            first.push(answer(n, &format!("fill{n}"), text(&"word ".repeat(400))));
        }
        first.push(user(601, json!("No, that is wrong")));
        first.push(answer(602, "m2", call("late")));
        let first = lines(first);
        let second = first.clone()
            + &lines(vec![
                user(603, failed("early")),
                answer(604, "m2", text("Second part of the same answer")),
                user(605, failed("late")),
                user(606, json!("Try again")),
                answer(607, "m3", text("Done")),
            ]);
        let third = second.clone()
            + &lines(vec![
                user(608, json!("Thanks")),
                answer(609, "m4", text("You are welcome")),
            ]);
        // An answer that started long ago gets one more part.
        let fourth = third.clone() + &lines(vec![answer(610, "fill3", text("More"))]);
        let fifth = fourth.clone() + &lines(vec![user(611, json!("Next"))]);
        // The log is written again with another start.
        let sixth = fifth.replacen("Fix the parser", "Fix the writer", 1)
            + &lines(vec![answer(612, "m5", text("Next is done"))]);
        let seventh = lines(vec![user(0, json!("Short now"))]);

        let folder = temp_folder("claude");
        let log = folder.join("s.jsonl");
        check(
            &log,
            &[first, second, third, fourth, fifth, sixth, seventh],
            &[false, true, true, false, false, false, false],
            |conn, point, summary| {
                claude::index_claude_log(conn, &log, point, summary).unwrap();
            },
        );
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_growing_codex_log_reads_the_same_as_a_complete_one() {
        let time = |n: usize| format!("2026-01-03T09:{:02}:{:02}Z", n / 60, n % 60);
        let item = |n: usize, payload: serde_json::Value| json!({"timestamp": time(n), "type": "response_item", "payload": payload});
        let message = |n: usize, role: &str, text: &str| {
            let kind = if role == "user" {
                "input_text"
            } else {
                "output_text"
            };
            item(
                n,
                json!({"type": "message", "role": role, "content": [{"type": kind, "text": text}]}),
            )
        };
        let call = |n: usize, id: &str| {
            item(
                n,
                json!({"type": "function_call", "call_id": id, "name": "shell", "arguments": "{\"cmd\":\"make\"}"}),
            )
        };
        let result = |n: usize, id: &str| {
            item(
                n,
                json!({"type": "function_call_output", "call_id": id, "output": "Process exited with code 2"}),
            )
        };
        let total = |n: usize| {
            json!({"timestamp": time(n), "type": "event_msg", "payload": {"type": "token_count", "info": {
                "total_token_usage": {"input_tokens": 100 * n, "output_tokens": 10 * n, "cached_input_tokens": 5 * n}}}})
        };
        let mut first = vec![
            json!({"timestamp": time(0), "type": "session_meta", "payload": {"cwd": "/tmp/synthetic", "model": "gpt-5-codex"}}),
            message(1, "user", "Fix the parser"),
            call(2, "early"),
        ];
        for n in 3..603 {
            first.push(message(n, "assistant", &"word ".repeat(400)));
            first.push(total(n));
        }
        first.push(message(603, "user", "No, that is wrong"));
        first.push(call(604, "late"));
        let first = lines(first);
        let second = first.clone()
            + &lines(vec![
                result(605, "early"),
                result(606, "late"),
                total(607),
                message(608, "user", "Try again"),
                message(609, "assistant", "Done"),
                total(610),
            ]);
        let third = second.clone()
            + &lines(vec![
                message(611, "user", "Thanks"),
                message(612, "assistant", "You are welcome"),
                total(613),
            ]);
        let fourth = lines(vec![message(1, "user", "Short now")]);

        let folder = temp_folder("codex");
        let log = folder.join("rollout-1.jsonl");
        check(
            &log,
            &[first, second, third, fourth],
            &[false, true, true, false],
            |conn, point, summary| {
                codex::index_codex_log(conn, &folder, &log, point, summary).unwrap();
            },
        );
        let _ = std::fs::remove_dir_all(&folder);
    }
}
