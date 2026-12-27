use anyhow::Result;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

use super::{
    codex_usage::{self, Request},
    content_text, file_needs_indexing,
    growing::{Checkpoint, Lines},
    mark_file_indexed, message_text, persist_session_from, ParsedEvent, ParsedSession, ScanSummary,
};

/// Every log below `root`, with its name.
fn logs(root: &Path) -> Vec<(String, PathBuf)> {
    // Codex moves old sessions to a folder next to the current ones, and
    // compresses logs it no longer writes to.
    let archive = root
        .parent()
        .filter(|_| root.ends_with("sessions"))
        .map(|home| home.join("archived_sessions"))
        .filter(|archive| archive.is_dir());
    std::iter::once(root.to_path_buf())
        .chain(archive)
        .flat_map(|folder| WalkDir::new(folder).max_depth(5).sort_by_file_name())
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter_map(|e| Some((session_name(e.path())?, e.into_path())))
        .collect()
}

/// Logs name another session by its thread id, the end of its file name.
fn threads(files: &[(String, PathBuf)]) -> HashMap<&str, &str> {
    files
        .iter()
        .filter_map(|(name, _)| Some((name.get(name.len().checked_sub(36)?..)?, name.as_str())))
        .collect()
}

pub fn index_codex_dir(
    conn: &mut Connection,
    root: &Path,
    summary: &mut ScanSummary,
) -> Result<()> {
    let files = logs(root);
    let threads = threads(&files);
    let mut seen = HashSet::new();
    for (name, path) in &files {
        // While a log is moved or compressed, both copies exist.
        if !seen.insert(name) {
            continue;
        }

        index_log(conn, path, &threads, &mut None, summary)?;
    }
    Ok(())
}

/// Read one log below `root`, if it changed. `point` is where the last read
/// of a large log ended its earlier part, and gets the place for the next.
pub fn index_codex_log(
    conn: &mut Connection,
    root: &Path,
    path: &Path,
    point: &mut Option<Checkpoint<LogState>>,
    summary: &mut ScanSummary,
) -> Result<()> {
    if point.is_some() {
        // The start of the log, which can name another session, is known.
        return index_log(conn, path, &HashMap::new(), point, summary);
    }
    let files = logs(root);
    index_log(conn, path, &threads(&files), point, summary)
}

fn index_log(
    conn: &mut Connection,
    path: &Path,
    threads: &HashMap<&str, &str>,
    point: &mut Option<Checkpoint<LogState>>,
    summary: &mut ScanSummary,
) -> Result<()> {
    let Ok((needs, size, mtime)) = file_needs_indexing(conn, path) else {
        return Ok(());
    };
    if !needs {
        summary.files_skipped += 1;
        return Ok(());
    }

    if let Err(e) = index_codex_file(conn, path, threads, point, summary) {
        summary.errors.push(format!("{}: {}", path.display(), e));
        return Ok(());
    }

    mark_file_indexed(conn, path, "codex_cli", size, mtime)?;
    summary.files_scanned += 1;
    Ok(())
}

/// File name without `.jsonl` or `.jsonl.zst`; `None` for other files.
fn session_name(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let name = name.strip_suffix(".zst").unwrap_or(name);
    name.strip_suffix(".jsonl").map(str::to_string)
}

/// Put a request on the reply it produced: the newest assistant event since
/// the previous request. Without one, it gets a hidden `usage` event.
fn attach_usage(events: &mut Vec<ParsedEvent>, seq: i64, timestamp: &str, request: Request) {
    let reply = events
        .iter()
        .rposition(|e| e.role == "assistant" || e.role == "user" || e.has_tokens())
        .filter(|i| events[*i].role == "assistant" && !events[*i].has_tokens());
    let index = reply.unwrap_or_else(|| {
        let mut event = ParsedEvent::new(seq, "assistant", "usage", "");
        event.timestamp = Some(timestamp.to_string());
        events.push(event);
        events.len() - 1
    });
    let event = &mut events[index];
    event.input_tokens = request.input;
    event.output_tokens = request.output;
    event.cache_read_tokens = request.cache_read;
    event.cache_write_tokens = request.cache_write;
    event.model = Some(request.model);
    event.speed = request.speed.map(str::to_string);
}

/// The session that started this one. A subagent of a forked session names
/// both; the thread that started it is the closer link.
fn parent(meta: &Value, threads: &HashMap<&str, &str>) -> Option<(String, &'static str)> {
    let (id, kind) = match meta["parent_thread_id"].as_str() {
        Some(id) => (id, "subagent"),
        None => (meta["forked_from_id"].as_str()?, "fork"),
    };
    let name = threads.get(id).copied().unwrap_or(id);
    Some((format!("codex:{name}"), kind))
}

/// What the reader knows at a line.
#[derive(Clone, Default)]
pub struct LogState {
    has_meta: bool,
    title: Option<String>,
    cwd: Option<String>,
    started_at: Option<String>,
    ended_at: Option<String>,
    primary_model: Option<String>,
    git_branch: Option<String>,
    git_commit: Option<String>,
    parent: Option<(String, &'static str)>,
    usage: codex_usage::Reader,
}

fn index_codex_file(
    conn: &mut Connection,
    path: &Path,
    threads: &HashMap<&str, &str>,
    point: &mut Option<Checkpoint<LogState>>,
    summary: &mut ScanSummary,
) -> Result<()> {
    let earlier = point.take();
    let opened = earlier.and_then(|p| p.open(conn, path).map(|file| (p, file)));
    let (earlier, file) = match opened {
        Some((point, file)) => (Some(point), file),
        None => (None, File::open(path)?),
    };
    let (offset, line) = earlier.as_ref().map_or((0, 0), |p| (p.offset(), p.lines));
    let reader: Box<dyn BufRead> = if path.extension().is_some_and(|e| e == "zst") {
        Box::new(BufReader::new(zstd::Decoder::new(file)?))
    } else {
        Box::new(BufReader::new(file))
    };

    let file_stem = session_name(path).unwrap_or_else(|| "unknown".to_string());

    let mut session = ParsedSession::new(format!("codex:{file_stem}"), "codex_cli");
    let mut state = match &earlier {
        Some(point) => point.state.clone(),
        None => LogState::default(),
    };
    // The place of the last user message, with the number of events before it.
    let mut last_user: Option<((u64, usize), LogState, usize)> = None;
    let mut events: Vec<ParsedEvent> = Vec::new();
    let mut lines = Lines::new(reader, offset, line);

    while let Some((place, val)) = lines.next_json() {
        let idx = place.1;
        if val["type"] == "response_item"
            && val["payload"]["type"] == "message"
            && val["payload"]["role"] == "user"
        {
            last_user = Some((place, state.clone(), events.len()));
        }
        let LogState {
            has_meta,
            title,
            cwd,
            started_at,
            ended_at,
            primary_model,
            git_branch,
            git_commit,
            parent: session_parent,
            usage,
        } = &mut state;

        let ts = val
            .get("timestamp")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if let Some(ref t) = ts {
            if started_at.is_none() {
                *started_at = Some(t.clone());
            }
            *ended_at = Some(t.clone());
        }

        for request in usage.read(&val) {
            let time = ts.as_deref().unwrap_or_default();
            attach_usage(&mut events, (idx + 1) as i64, time, request);
        }

        let rec_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let payload = val.get("payload").unwrap_or(&val);

        // A fork also has the start record of the session it came from.
        if rec_type == "session_meta" && !std::mem::replace(has_meta, true) {
            let git = |key: &str| payload["git"][key].as_str().map(str::to_string);
            *git_branch = git("branch");
            *git_commit = git("commit_hash");
            *session_parent = parent(payload, threads);
        }
        if rec_type == "session_meta" || rec_type == "turn_context" {
            if cwd.is_none() {
                if let Some(c) = payload.get("cwd").and_then(|v| v.as_str()) {
                    *cwd = Some(c.to_string());
                }
            }
            if let Some(m) = payload.get("model").and_then(|v| v.as_str()) {
                if !m.trim().is_empty() {
                    *primary_model = Some(m.to_string());
                }
            }
            continue;
        }

        if rec_type == "response_item" {
            let ptype = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if ptype == "message" || ptype == "agent_message" {
                let role = payload
                    .get("role")
                    .and_then(|v| v.as_str())
                    .unwrap_or("assistant")
                    .to_string();
                let text = message_text(&payload["content"]);
                if role == "user" && title.is_none() && !text.trim().is_empty() {
                    *title = Some(
                        text.lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(120)
                            .collect(),
                    );
                }
                let mut ev = ParsedEvent::new((idx + 1) as i64, &role, "message", text);
                ev.timestamp = ts;
                ev.model = primary_model.clone();
                events.push(ev);
            } else if ptype == "reasoning" {
                // Most reasoning is encrypted. Some models add a summary.
                let text = [&payload["summary"], &payload["content"]]
                    .map(content_text)
                    .join("\n");
                if text.trim().is_empty() {
                    continue;
                }
                let mut ev =
                    ParsedEvent::new((idx + 1) as i64, "assistant", "thinking", text.trim());
                ev.timestamp = ts;
                ev.model = primary_model.clone();
                events.push(ev);
            } else if matches!(
                ptype,
                "function_call" | "custom_tool_call" | "tool_search_call" | "web_search_call"
            ) {
                // Searches have no name; their type says what they are.
                let tname = payload["name"]
                    .as_str()
                    .unwrap_or(ptype.trim_end_matches("_call"))
                    .to_string();
                let args = ["arguments", "input", "action"]
                    .iter()
                    .find_map(|key| payload.get(*key))
                    .map(|args| match args {
                        Value::String(text) => text.clone(),
                        other => other.to_string(),
                    })
                    .unwrap_or_default();
                let call_id = payload
                    .get("call_id")
                    .or_else(|| payload.get("callId"))
                    .or_else(|| payload.get("tool_use_id"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                let mut ev = ParsedEvent::new((idx + 1) as i64, "assistant", "tool_use", args);
                ev.timestamp = ts;
                ev.model = primary_model.clone();
                ev.tool_name = Some(tname);
                ev.tool_call_id = call_id;
                events.push(ev);
            } else if matches!(
                ptype,
                "function_call_output" | "custom_tool_call_output" | "tool_search_output"
            ) {
                let output = payload.get("output").unwrap_or(&payload["tools"]);
                let out_str = content_text(output);
                let is_err = codex_output_is_error(payload, &out_str);
                let call_id = payload
                    .get("call_id")
                    .or_else(|| payload.get("callId"))
                    .or_else(|| payload.get("tool_use_id"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                let mut ev = ParsedEvent::new((idx + 1) as i64, "tool", "tool_result", out_str);
                ev.timestamp = ts;
                ev.model = primary_model.clone();
                ev.tool_result_for = call_id;
                ev.is_error = is_err;
                events.push(ev);
            }
        }
    }

    if events.is_empty() {
        return Ok(());
    }

    session.file_path = Some(path.to_string_lossy().to_string());
    session.title = state.title.or_else(|| Some(format!("Codex {file_stem}")));
    session.cwd = state.cwd;
    session.primary_model = state.primary_model;
    session.started_at = state.started_at;
    session.ended_at = state.ended_at;
    session.git_branch = state.git_branch;
    session.git_commit = state.git_commit;
    session.parent = state.parent;
    session.events = events;

    let id = session.id.clone();
    let next = persist_session_from(
        conn,
        session,
        earlier.as_ref().map(|p| &p.earlier),
        last_user.as_ref().map(|u| u.2),
        summary,
    )?;
    *point = match (last_user, next) {
        (Some((place, state, _)), Some(next)) => {
            Checkpoint::new(path, &id, place, state, next, HashSet::new())
        }
        _ => earlier,
    };
    Ok(())
}

fn codex_output_is_error(payload: &Value, output: &str) -> bool {
    if payload
        .get("is_error")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        return true;
    }
    if let Some(status) = payload.get("status").and_then(|v| v.as_str()) {
        let l = status.to_lowercase();
        if l.contains("error") || l.contains("fail") {
            return true;
        }
    }
    let lower = output.to_lowercase();
    if lower.contains("traceback") || lower.contains("error:") || lower.contains("command failed") {
        return true;
    }
    for line in lower.lines() {
        let line = line.trim();
        let rest = line
            .strip_prefix("exit code:")
            .or_else(|| line.strip_prefix("exit code "))
            .or_else(|| line.strip_prefix("exit status"))
            .or_else(|| line.strip_prefix("process exited with code"));
        if let Some(rest) = rest {
            let code = rest.trim().trim_start_matches(':').trim();
            let digits: String = code.chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<i64>() {
                if n != 0 {
                    return true;
                }
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::{count, memory_db};

    #[test]
    fn handles_cumulative_token_counters_and_error_patterns() {
        let dir = std::env::temp_dir().join(format!(
            "palinex_codex_cumulative_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout-cum.jsonl");
        let lines = [
            r#"{"timestamp":"2026-01-04T09:00:00Z","type":"session_meta","payload":{"cwd":"/tmp/synthetic/codex","model":"gpt-5-codex"}}"#,
            r#"{"timestamp":"2026-01-04T09:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Run tests"}]}}"#,
            r#"{"timestamp":"2026-01-04T09:00:02Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"output_tokens":20,"cached_input_tokens":10}}}}"#,
            r#"{"timestamp":"2026-01-04T09:00:03Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":150,"output_tokens":30,"cached_input_tokens":15}}}}"#,
            r#"{"timestamp":"2026-01-04T09:00:04Z","type":"response_item","payload":{"type":"function_call","call_id":"c1","name":"shell","arguments":"{}"}}"#,
            r#"{"timestamp":"2026-01-04T09:00:05Z","type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"Process exited with code 2"}}"#,
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();
        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_codex_dir(&mut conn, &dir, &mut summary).unwrap();
        let (input, output, cache_r, errors): (i64, i64, i64, i64) = conn
            .query_row(
                "SELECT input_tokens, output_tokens, cache_read_tokens, error_signals FROM sessions WHERE id = 'codex:rollout-cum'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(input, 135); // without the cached part
        assert_eq!(output, 30);
        assert_eq!(cache_r, 15);
        assert_eq!(errors, 1);
        let tool_error: i64 = conn
            .query_row(
                "SELECT is_error FROM tool_calls WHERE tool_name = 'shell'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tool_error, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn indexes_synthetic_codex_jsonl() {
        let dir = std::env::temp_dir().join(format!("palinex_codex_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("rollout-001.jsonl");
        let lines = [
            r#"{"timestamp":"2026-01-03T09:00:00Z","type":"session_meta","payload":{"cwd":"/tmp/synthetic-codex","model":"gpt-5-codex"}}"#,
            r#"{"timestamp":"2026-01-03T09:00:01Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Fix the failing test"}]}}"#,
            r#"{"timestamp":"2026-01-03T09:00:02Z","type":"response_item","payload":{"type":"function_call","call_id":"call-1","name":"shell","arguments":"{\"cmd\":\"cargo test\"}"}}"#,
            r#"{"timestamp":"2026-01-03T09:00:03Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call-1","output":"Exit code: 1\nerror: test failed"}}"#,
            r#"{"timestamp":"2026-01-03T09:00:04Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":200,"output_tokens":40,"cached_input_tokens":20}}}}"#,
            r#"{"timestamp":"2026-01-03T09:00:05Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Fixed the test."}]}}"#,
            r#"{"timestamp":"2026-01-03T09:00:06Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"No, that's wrong, try again"}]}}"#,
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();

        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_codex_dir(&mut conn, &dir, &mut summary).unwrap();

        assert_eq!(summary.sessions_indexed, 1);
        assert_eq!(count(&conn, "sessions"), 1);
        assert_eq!(count(&conn, "events"), 5);
        assert_eq!(count(&conn, "events_fts"), 5);
        assert_eq!(count(&conn, "tool_calls"), 1);
        assert_eq!(count(&conn, "model_usage"), 1);

        let (corrections, errors, tools, tokens): (i64, i64, i64, i64) = conn
            .query_row(
                "SELECT correction_signals, error_signals, tool_call_count, input_tokens FROM sessions WHERE id = 'codex:rollout-001'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(corrections, 1);
        assert_eq!(errors, 1);
        assert_eq!(tools, 1);
        assert_eq!(tokens, 180); // without the cached part

        let tool_error: i64 = conn
            .query_row(
                "SELECT is_error FROM tool_calls WHERE tool_name = 'shell'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tool_error, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
