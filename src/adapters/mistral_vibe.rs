//! Mistral Vibe sessions.
//!
//! Vibe keeps one folder per session: a snapshot of the conversation, split
//! into chunks, and a journal of what happened around it. The journal names
//! the token counts of every request, but Vibe deletes its older parts. The
//! snapshot still has the total, so the part without details is spread evenly
//! over the replies it covers. Totals are exact; only the time of older
//! requests is estimated.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat};
use rusqlite::Connection;
use serde_json::Value;

use super::{
    content_text, fingerprint_changed, mark_fingerprint_indexed, persist_parsed_session,
    ParsedEvent, ParsedSession, ScanSummary,
};

const SOURCE: &str = "mistral_vibe";

/// Input without the cached part, cached input, cache write, output.
type Counts = [i64; 4];

/// `root` is `~/.vibe/logs/session`.
pub fn index_vibe_dir(conn: &mut Connection, root: &Path, summary: &mut ScanSummary) -> Result<()> {
    let Ok(folders) = std::fs::read_dir(root.join("unified")) else {
        return Ok(());
    };
    let mut folders: Vec<PathBuf> = folders.filter_map(|e| Some(e.ok()?.path())).collect();
    folders.sort();
    for folder in folders {
        let current = folder.join("CURRENT");
        if !current.is_file() {
            continue;
        }
        let key = current.to_string_lossy().to_string();
        let (size, mtime) = fingerprint(&folder);
        if !fingerprint_changed(conn, &key, size, mtime)? {
            summary.files_skipped += 1;
            continue;
        }
        match read_session(&folder) {
            Ok(mut session) => {
                session.file_path = Some(key.clone());
                persist_parsed_session(conn, session, summary)?;
            }
            Err(e) => {
                summary.errors.push(format!("{key}: {e:#}"));
                continue;
            }
        }
        mark_fingerprint_indexed(conn, &key, SOURCE, size, mtime)?;
        summary.files_scanned += 1;
    }
    Ok(())
}

/// A session changes by growing its journal or by pointing `CURRENT` at a new
/// snapshot.
fn fingerprint(folder: &Path) -> (i64, i64) {
    let (mut size, mut mtime) = (0, 0);
    for path in journals(folder)
        .into_iter()
        .chain([folder.join("CURRENT"), folder.join("listing-summary.json")])
    {
        let Ok(meta) = std::fs::metadata(path) else {
            continue;
        };
        size += meta.len() as i64;
        let modified = meta.modified().ok();
        let seconds = modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok());
        mtime = mtime.max(seconds.map_or(0, |s| s.as_secs() as i64));
    }
    (size, mtime)
}

fn journals(folder: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(folder.join("journal"))
        .map(|entries| entries.filter_map(|e| Some(e.ok()?.path())).collect())
        .unwrap_or_default();
    files.retain(|p| p.extension().is_some_and(|e| e == "jsonl"));
    // Names are sequence numbers padded with zeros.
    files.sort();
    files
}

fn read_json(path: &Path) -> Result<Value> {
    let text = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    serde_json::from_slice(&text).with_context(|| format!("invalid JSON in {}", path.display()))
}

/// Counts as Vibe writes them: input includes the cached part, output includes
/// thinking. Journals and snapshots spell the names differently.
fn counts(usage: &Value) -> Option<Counts> {
    let field = |snake: &str, camel: &str| {
        let value = usage.get(snake).or_else(|| usage.get(camel));
        value.and_then(Value::as_i64)
    };
    let input = field("input_tokens", "inputTokens")?;
    let cached = field("cached_input_tokens", "cachedInputTokens").unwrap_or(0);
    let written = field("cache_write_tokens", "cacheWriteTokens").unwrap_or(0);
    Some([
        (input - cached - written).max(0),
        cached,
        written,
        field("output_tokens", "outputTokens").unwrap_or(0),
    ])
}

/// Everything a session folder holds about one conversation.
#[derive(Default)]
struct Conversation {
    entries: Vec<Value>,
    positions: HashMap<String, usize>,
    /// Requests named in the journal, by id, with their time.
    requests: BTreeMap<String, (i64, Counts)>,
    /// Latest running total.
    total: Option<Counts>,
}

impl Conversation {
    fn put(&mut self, entry: &Value) {
        let id = entry.get("id").and_then(Value::as_str).unwrap_or_default();
        match self.positions.get(id) {
            Some(position) => self.entries[*position] = entry.clone(),
            None => {
                self.positions.insert(id.to_string(), self.entries.len());
                self.entries.push(entry.clone());
            }
        }
    }

    fn read_journal_line(&mut self, line: &Value, snapshot: i64) {
        let payload = &line["payload"];
        match line["type"].as_str() {
            Some("core_input") => {
                let input = &payload["input"];
                let command = &input["command"];
                if let (Some(usage), Some(time)) = (
                    counts(&command["result"]["usage"]),
                    input["determinism"]["time_unix_ms"].as_i64(),
                ) {
                    let id = match command["action_id"].as_str() {
                        Some(id) => id.to_string(),
                        None => line["sequence"].to_string(),
                    };
                    self.requests.insert(id, (time, usage));
                }
            }
            Some("projection_delta") => {
                let newer = line["sequence"].as_i64().unwrap_or(0) > snapshot;
                for change in payload["delta"].as_array().into_iter().flatten() {
                    if let Some(total) = counts(&change["state"]["session"]["tokenUsage"]) {
                        self.total = Some(total);
                    }
                    // Older changes are in the snapshot already.
                    if newer && change["entry"].is_object() {
                        self.put(&change["entry"]);
                    }
                }
            }
            _ => {}
        }
    }
}

fn read_session(folder: &Path) -> Result<ParsedSession> {
    let current = read_json(&folder.join("CURRENT"))?;
    let generation = current["generation"].as_str().context("no snapshot name")?;
    let generation = folder.join("generations").join(generation);
    let manifest = read_json(&generation.join("manifest.json"))?;
    let runtime = read_json(&generation.join("runtime-state.json"))?;

    let mut conversation = Conversation::default();
    let chunks = manifest["projection_state"]["chunks"].as_array();
    for chunk in chunks.into_iter().flatten().filter_map(Value::as_str) {
        let chunk = read_json(&folder.join("chunks").join(format!("{chunk}.json")))?;
        for entry in chunk.as_array().into_iter().flatten() {
            conversation.put(entry);
        }
    }
    let snapshot = manifest["snapshot_sequence"].as_i64().unwrap_or(0);
    for path in journals(folder) {
        let text = std::fs::read_to_string(&path)?;
        // The last line can be incomplete while Vibe is running.
        for line in text.lines().filter_map(|l| serde_json::from_str(l).ok()) {
            conversation.read_journal_line(&line, snapshot);
        }
    }
    let checkpoint = read_json(&generation.join("checkpoint.json")).unwrap_or_default();
    let saved = counts(&checkpoint["committed_token_usage"]);
    // The journal goes past the snapshot, except when it was just emptied.
    let totals = [conversation.total, saved].into_iter().flatten();
    let total = totals.max_by_key(|t| t.iter().sum::<i64>());

    let info = &runtime["session_metadata"];
    let projection = read_json(&generation.join("projection-state.json")).unwrap_or_default();
    let first_model = projection
        .pointer("/session_api/agent_config/completion/model")
        .and_then(Value::as_str);
    let model = info["active_model"]
        .as_str()
        .map(str::to_string)
        .or_else(|| parent_model(folder, &runtime))
        .or_else(|| first_model.map(str::to_string));

    let summary = read_json(&folder.join("listing-summary.json")).unwrap_or_default();
    let id = folder.file_name().unwrap_or_default().to_string_lossy();
    let mut session = ParsedSession::new(format!("vibe:{id}"), SOURCE);
    session.title = summary
        .pointer("/entry/session/title")
        .and_then(Value::as_str)
        .map(|t| t.trim().chars().take(120).collect::<String>())
        .filter(|t| !t.is_empty())
        .or_else(|| Some(format!("Mistral Vibe {id}")));
    session.cwd = info["cwd"].as_str().map(str::to_string);
    session.primary_model = model.clone();
    session.parent = runtime["identity"]["parent_session_id"]
        .as_str()
        .map(|parent| (format!("vibe:{parent}"), "subagent"));

    let changes: Vec<(i64, String)> = conversation
        .entries
        .iter()
        .filter(|e| e["kind"] == "model_change")
        .filter_map(|e| {
            let model = e["details"]["model"].as_str()?;
            Some((created_at(e), model.to_string()))
        })
        .collect();
    let model_at = |time: i64| match changes.iter().rev().find(|(at, _)| *at <= time) {
        Some((_, changed)) => Some(changed.clone()),
        None if changes.is_empty() => model.clone(),
        None => first_model.map(str::to_string).or_else(|| model.clone()),
    };

    let requests = request_times(&conversation, total);
    session.events = events(&conversation.entries, &requests, model_at);
    Ok(session)
}

/// Subagents do not record their model. They run with their parent's.
fn parent_model(folder: &Path, runtime: &Value) -> Option<String> {
    let parent = runtime["identity"]["parent_session_id"].as_str()?;
    let parent = folder.with_file_name(parent).join("listing-summary.json");
    let summary = read_json(&parent).ok()?;
    let model = summary.pointer("/entry/metadata/active_model")?;
    model.as_str().map(str::to_string)
}

fn created_at(entry: &Value) -> i64 {
    entry["createdAt"].as_i64().unwrap_or(0)
}

/// Text, thinking and tool calls of one reply share its time.
fn is_reply(entry: &Value) -> bool {
    match entry["type"].as_str() {
        Some("reasoning" | "effect") => true,
        Some("message") => entry["role"] == "assistant",
        _ => false,
    }
}

/// When each request was answered and what it used.
fn request_times(conversation: &Conversation, total: Option<Counts>) -> Vec<(i64, Counts)> {
    let mut requests: Vec<(i64, Counts)> = conversation.requests.values().copied().collect();
    requests.sort_unstable();
    let mut rest = total.unwrap_or_default();
    for (_, used) in &requests {
        for (left, used) in rest.iter_mut().zip(used) {
            *left = (*left - used).max(0);
        }
    }
    if rest == [0; 4] {
        return requests;
    }
    let first_known = requests.first().map_or(i64::MAX, |(time, _)| *time);
    let replies = conversation.entries.iter().filter(|e| is_reply(e));
    let mut earlier: Vec<i64> = replies
        .map(created_at)
        .filter(|time| *time > 0 && *time < first_known)
        .collect::<BTreeSet<i64>>()
        .into_iter()
        .collect();
    if earlier.is_empty() {
        let start = conversation.entries.iter().map(created_at).find(|t| *t > 0);
        earlier.extend(start.or(requests.first().map(|(time, _)| *time)));
    }
    let count = earlier.len() as i64;
    let spread = earlier.into_iter().enumerate().map(|(i, time)| {
        // The first replies take what does not divide evenly.
        let share = |n: i64| n / count + i64::from((i as i64) < n % count);
        (time, rest.map(share))
    });
    let mut all: Vec<(i64, Counts)> = spread.collect();
    all.extend(requests);
    all
}

fn new_event(time: i64, role: &str, kind: &str, text: &str) -> ParsedEvent {
    let mut event = ParsedEvent::new(0, role, kind, text);
    event.timestamp = DateTime::from_timestamp_millis(time)
        .map(|t| t.to_rfc3339_opts(SecondsFormat::Millis, true));
    event
}

fn events(
    entries: &[Value],
    requests: &[(i64, Counts)],
    model_at: impl Fn(i64) -> Option<String>,
) -> Vec<ParsedEvent> {
    let mut out: Vec<(i64, ParsedEvent)> = Vec::new();
    for entry in entries {
        let time = created_at(entry);
        match entry["type"].as_str() {
            Some("message") => {
                let text = plain_text(&entry["content"]);
                let (role, text) = match entry["role"].as_str() {
                    Some("user") => ("user", without_t3_instructions(&text)),
                    _ => ("assistant", text.as_str()),
                };
                if !text.trim().is_empty() {
                    out.push((time, new_event(time, role, "message", text)));
                }
            }
            Some("reasoning") => {
                let text = entry["text"].as_str().unwrap_or_default();
                if !text.trim().is_empty() {
                    out.push((time, new_event(time, "assistant", "thinking", text)));
                }
            }
            Some("effect") => {
                let (detail, state) = (&entry["detail"], &entry["state"]);
                let name = detail["toolName"].as_str().or(detail["kind"].as_str());
                let id = entry["id"].as_str().map(str::to_string);
                let input = detail["input"].to_string();
                let mut call = new_event(time, "assistant", "tool_use", &input);
                call.tool_name = Some(name.unwrap_or("tool").to_string());
                call.tool_call_id = id.clone();
                out.push((time, call));

                let end = entry["updatedAt"].as_i64().unwrap_or(time).max(time);
                let output = output_text(&state["output"]);
                let mut result = new_event(end, "tool", "tool_result", &output);
                result.tool_result_for = id;
                result.is_error = state["status"] == "failed";
                out.push((end, result));
            }
            _ => {}
        }
    }

    for (time, [input, cached, written, output]) in requests {
        let reply = out.iter().position(|(at, e)| {
            let reply = e.role == "assistant" && e.event_type != "thinking";
            at == time && reply && !e.has_tokens()
        });
        let index = reply.unwrap_or_else(|| {
            out.push((*time, new_event(*time, "assistant", "usage", "")));
            out.len() - 1
        });
        let event = &mut out[index].1;
        event.input_tokens = *input;
        event.cache_read_tokens = *cached;
        event.cache_write_tokens = *written;
        event.output_tokens = *output;
    }

    out.sort_by_key(|(time, _)| *time);
    let mut events = Vec::with_capacity(out.len());
    for (time, mut event) in out {
        event.seq = events.len() as i64 + 1;
        if event.role == "assistant" {
            event.model = model_at(time);
            // Mistral hosts other makers' models too, at its own prices.
            event.rate_model = event.model.as_ref().map(|m| format!("mistral/{m}"));
        }
        events.push(event);
    }
    events
}

fn plain_text(content: &Value) -> String {
    let parts = content.as_array().into_iter().flatten();
    parts
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

fn output_text(output: &Value) -> String {
    let text = content_text(&output["content"]);
    if !text.is_empty() {
        return text;
    }
    match &output["structured_content"] {
        Value::Null if output.is_null() => String::new(),
        Value::Null => output.to_string(),
        structured => structured.to_string(),
    }
}

/// T3 Code puts its own instructions before what the user typed.
fn without_t3_instructions(text: &str) -> &str {
    const END: &str = "</t3_code_instructions>";
    if !text.trim_start().starts_with("<t3_code_instructions>") {
        return text;
    }
    text.find(END)
        .map_or(text, |end| text[end + END.len()..].trim_start())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::memory_db;
    use serde_json::json;

    #[test]
    fn counts_known_requests_exactly_and_spreads_the_rest() {
        let root = std::env::temp_dir().join(format!("palinex_vibe_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let folder = root.join("unified").join("s1");
        let write = |path: &str, value: String| {
            let path = folder.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, value).unwrap();
        };
        let start = 1_797_000_000_000i64;
        let entry = |id: &str, at: i64, role: &str, text: &str| {
            json!({"id": id, "type": "message", "role": role, "createdAt": start + at,
                   "updatedAt": start + at, "content": [{"type": "text", "text": text}]})
        };
        let tool = json!({"id": "t", "type": "effect", "createdAt": start + 3000,
            "updatedAt": start + 4000,
            "detail": {"kind": "tool", "toolName": "file_system.bash", "input": {"command": "x"}},
            "state": {"status": "failed", "output": {"type": "failure",
                      "content": [{"type": "text", "text": "boom"}]}}});
        let ask = "<t3_code_instructions>hidden</t3_code_instructions>\n\nFix it";
        write("CURRENT", json!({"generation": "0002"}).to_string());
        write(
            "generations/0002/manifest.json",
            json!({"snapshot_sequence": 2, "projection_state": {"chunks": ["a"]}}).to_string(),
        );
        write(
            "generations/0002/runtime-state.json",
            json!({"session_metadata": {"active_model": "mistral-5-0-flash", "cwd": "/work/demo"}})
                .to_string(),
        );
        write(
            "chunks/a.json",
            json!([
                entry("u", 0, "user", ask),
                entry("m1", 1000, "assistant", "One"),
                entry("m2", 2000, "assistant", "Two"),
                tool
            ])
            .to_string(),
        );
        // The last request has details; the other 301 input tokens do not.
        let journal = [
            json!({"sequence": 3, "type": "core_input", "payload": {"input": {
                "determinism": {"time_unix_ms": start + 3000},
                "command": {"action_id": "r3", "result": {"usage": {
                    "input_tokens": 100, "cached_input_tokens": 80, "output_tokens": 7}}}}}}),
            json!({"sequence": 4, "type": "projection_delta", "payload": {"delta": [
                {"op": "set_envelope", "state": {"session": {"tokenUsage": {
                    "inputTokens": 401, "cachedInputTokens": 80, "outputTokens": 17}}}},
                {"op": "append_entry", "entry": entry("m3", 5000, "assistant", "Done")}]}}),
        ];
        write(
            "journal/0003.jsonl",
            format!("{}\n{}\n{{\"cut", journal[0], journal[1]),
        );

        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        for _ in 0..2 {
            index_vibe_dir(&mut conn, &root, &mut summary).unwrap();
        }
        let _ = std::fs::remove_dir_all(&root);
        assert!(summary.errors.is_empty(), "{:?}", summary.errors);
        assert_eq!((summary.files_scanned, summary.files_skipped), (1, 1));

        let rows: Vec<(String, String, i64, i64, i64)> = conn
            .prepare(
                "SELECT event_type, content, input_tokens, cache_read_tokens, output_tokens
                 FROM events ORDER BY seq",
            )
            .unwrap()
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let row = |kind: &str, text: &str, i, c, o| (kind.to_string(), text.to_string(), i, c, o);
        assert_eq!(
            rows,
            [
                row("message", "Fix it", 0, 0, 0),
                row("message", "One", 151, 0, 5),
                row("message", "Two", 150, 0, 5),
                row("tool_use", r#"{"command":"x"}"#, 20, 80, 7),
                row("tool_result", "boom", 0, 0, 0),
                row("message", "Done", 0, 0, 0),
            ]
        );
        let (errors, cost): (i64, f64) = conn
            .query_row(
                "SELECT error_signals, estimated_cost_usd FROM sessions",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(errors, 1);
        // $0.21 input, $0.025 cached and $0.60 output per million.
        let expected = (321.0 * 0.21 + 80.0 * 0.025 + 17.0 * 0.6) / 1e6;
        assert!((cost - expected).abs() < 1e-12, "{cost} {expected}");
    }
}
