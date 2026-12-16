use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use walkdir::WalkDir;

use super::{
    file_needs_indexing, mark_file_indexed, normalize_model_name, persist_parsed_session,
    ParsedEvent, ParsedSession, ScanSummary,
};

pub fn index_antigravity_dir(
    conn: &mut Connection,
    root: &Path,
    summary: &mut ScanSummary,
) -> Result<()> {
    if !root.exists() {
        return Ok(());
    }
    for entry in WalkDir::new(root)
        .max_depth(4)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let path = entry.path();
        if !path.is_file() || path.file_name().and_then(|s| s.to_str()) != Some("transcript.jsonl")
        {
            continue;
        }
        let is_logs = path
            .parent()
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            == Some("logs");
        let is_system_generated = path
            .parent()
            .and_then(|p| p.parent())
            .and_then(|p| p.file_name())
            .and_then(|s| s.to_str())
            == Some(".system_generated");
        if !is_logs || !is_system_generated {
            continue;
        }

        let (needs, size, mtime) = match file_needs_indexing(conn, path) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if !needs {
            summary.files_skipped += 1;
            continue;
        }
        if let Err(e) = index_antigravity_file(conn, root, path, summary) {
            summary.errors.push(format!("{}: {}", path.display(), e));
            continue;
        }
        mark_file_indexed(conn, path, "antigravity", size, mtime)?;
        summary.files_scanned += 1;
    }
    Ok(())
}

fn conversation_id_for(root: &Path, path: &Path) -> String {
    if let Ok(relative) = path.strip_prefix(root) {
        if let Some(first) = relative.components().next() {
            let value = first.as_os_str().to_string_lossy().to_string();
            if !value.is_empty() {
                return value;
            }
        }
    }
    path.parent()
        .and_then(|p| p.file_name())
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

fn index_antigravity_file(
    conn: &mut Connection,
    root: &Path,
    path: &Path,
    summary: &mut ScanSummary,
) -> Result<()> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let conversation_id = conversation_id_for(root, path);
    let session_id = format!("antigravity:{conversation_id}");

    let mut title: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut started_at: Option<String> = None;
    let mut ended_at: Option<String> = None;
    let mut primary_model: Option<String> = None;
    let mut events: Vec<ParsedEvent> = Vec::new();
    let mut seq = 0i64;
    let mut pending_tool_calls: VecDeque<String> = VecDeque::new();

    for line_res in reader.lines() {
        let Ok(line) = line_res else { continue };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let rec_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if rec_type == "SYSTEM_MESSAGE" {
            continue;
        }
        if cwd.is_none() {
            cwd = find_nested_workspace_path(&val);
        }
        let ts = extract_timestamp(
            val.get("created_at")
                .or_else(|| val.get("createdAt"))
                .or_else(|| val.get("timestamp")),
        );
        if let Some(ref t) = ts {
            if started_at.is_none() {
                started_at = Some(t.clone());
            }
            ended_at = Some(t.clone());
        }

        match rec_type {
            "USER_INPUT" => {
                let source = val.get("source").and_then(|v| v.as_str()).unwrap_or("");
                if source != "USER_EXPLICIT" {
                    continue;
                }
                let raw = extract_content(
                    val.get("content")
                        .or_else(|| val.get("text"))
                        .or_else(|| val.get("message")),
                );
                let text = clean_user_request(&raw);
                if text.is_empty() {
                    continue;
                }
                if title.is_none() {
                    if let Some(first_line) = text.lines().map(|l| l.trim()).find(|l| !l.is_empty())
                    {
                        title = Some(first_line.chars().take(120).collect());
                    }
                }
                pending_tool_calls.clear();
                seq += 1;
                let mut ev = ParsedEvent::new(
                    seq,
                    "user",
                    "message",
                    text.chars().take(16_000).collect::<String>(),
                );
                ev.timestamp = ts;
                events.push(ev);
            }
            "PLANNER_RESPONSE" => {
                let model = val
                    .get("model")
                    .and_then(|v| v.as_str())
                    .and_then(normalize_model_name);
                if primary_model.is_none() {
                    primary_model = model.clone();
                }
                let input_tokens = token_value(
                    &val,
                    &[
                        "input_tokens",
                        "inputTokens",
                        "input",
                        "prompt_tokens",
                        "promptTokens",
                    ],
                );
                let output_tokens = token_value(
                    &val,
                    &[
                        "output_tokens",
                        "outputTokens",
                        "output",
                        "completion_tokens",
                        "completionTokens",
                    ],
                );
                let cache_read_tokens = token_value(
                    &val,
                    &[
                        "cache_read_tokens",
                        "cached_tokens",
                        "cacheRead",
                        "cache_read_input_tokens",
                        "cached_input_tokens",
                    ],
                );
                let cache_write_tokens = token_value(
                    &val,
                    &[
                        "cache_write_tokens",
                        "cacheWrite",
                        "cache_creation_input_tokens",
                    ],
                );
                let content = extract_content(
                    val.get("content")
                        .or_else(|| val.get("text"))
                        .or_else(|| val.get("response")),
                );
                let tool_calls = val
                    .get("tool_calls")
                    .or_else(|| val.get("toolCalls"))
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();

                seq += 1;
                let mut ev = ParsedEvent::new(
                    seq,
                    "assistant",
                    "message",
                    content.chars().take(16_000).collect::<String>(),
                );
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                ev.input_tokens = input_tokens;
                ev.output_tokens = output_tokens;
                ev.cache_read_tokens = cache_read_tokens;
                ev.cache_write_tokens = cache_write_tokens;
                events.push(ev);

                pending_tool_calls.clear();
                for tc in tool_calls {
                    let name = tc
                        .get("name")
                        .or_else(|| tc.get("tool_name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let args = tc
                        .get("args")
                        .or_else(|| tc.get("arguments"))
                        .or_else(|| tc.get("input"))
                        .map(value_to_text)
                        .unwrap_or_default();
                    let call_id = tc
                        .get("id")
                        .or_else(|| tc.get("call_id"))
                        .or_else(|| tc.get("callId"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| format!("antigravity:call:{}", seq + 1));
                    seq += 1;
                    let mut use_ev = ParsedEvent::new(
                        seq,
                        "assistant",
                        "tool_use",
                        args.chars().take(4_000).collect::<String>(),
                    );
                    use_ev.timestamp = ts.clone();
                    use_ev.model = model.clone();
                    use_ev.tool_name = Some(name);
                    use_ev.tool_call_id = Some(call_id.clone());
                    events.push(use_ev);
                    pending_tool_calls.push_back(call_id);
                }
            }
            "GENERIC" => {
                let exit_code = val.get("exit_code").or_else(|| val.get("exitCode"));
                let is_error = match exit_code {
                    Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
                    Some(Value::String(s)) => {
                        s.trim().parse::<i64>().map(|n| n != 0).unwrap_or(false)
                    }
                    _ => false,
                };
                let content = extract_content(
                    val.get("content")
                        .or_else(|| val.get("output"))
                        .or_else(|| val.get("result"))
                        .or_else(|| val.get("text")),
                );
                // Pair results in FIFO order with pending calls from the preceding planner response.
                let result_for = pending_tool_calls.pop_front();
                seq += 1;
                let mut ev = ParsedEvent::new(
                    seq,
                    "tool",
                    "tool_result",
                    content.chars().take(4_000).collect::<String>(),
                );
                ev.timestamp = ts;
                ev.is_error = is_error;
                ev.tool_result_for = result_for;
                events.push(ev);
            }
            _ => {}
        }
    }

    if events.is_empty() {
        return Ok(());
    }

    let mut session = ParsedSession::new(session_id, "antigravity");
    session.file_path = Some(path.to_string_lossy().to_string());
    session.title = title.or_else(|| Some(format!("Antigravity {conversation_id}")));
    session.cwd = cwd;
    session.primary_model = primary_model;
    session.started_at = started_at;
    session.ended_at = ended_at;
    session.events = events;

    persist_parsed_session(conn, session, summary)
}

fn extract_timestamp(value: Option<&Value>) -> Option<String> {
    let value = value?;
    if let Some(s) = value.as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
        return None;
    }
    if let Some(ms) = value.as_i64() {
        let ms = if ms < 10_000_000_000 { ms * 1000 } else { ms };
        return DateTime::<Utc>::from_timestamp_millis(ms).map(|dt| dt.to_rfc3339());
    }
    None
}

fn find_nested_workspace_path(value: &Value) -> Option<String> {
    match value {
        Value::Object(map) => {
            for (key, val) in map {
                let lower = key.to_lowercase();
                if [
                    "cwd",
                    "workspace",
                    "workspace_path",
                    "workspacepath",
                    "workspace_folder",
                    "workspacefolder",
                    "project_root",
                    "projectroot",
                    "project_path",
                ]
                .contains(&lower.as_str())
                {
                    if let Some(s) = val.as_str() {
                        let trimmed = s.trim();
                        if !trimmed.is_empty()
                            && (trimmed.starts_with('/')
                                || trimmed.starts_with('\\')
                                || trimmed.as_bytes().get(1) == Some(&b':'))
                        {
                            return Some(trimmed.to_string());
                        }
                    }
                }
                if lower == "workspace" {
                    if let Some(obj) = val.as_object() {
                        for nested_key in ["path", "cwd", "root", "directory", "folder"] {
                            if let Some(s) = obj.get(nested_key).and_then(|v| v.as_str()) {
                                let trimmed = s.trim();
                                if !trimmed.is_empty()
                                    && (trimmed.starts_with('/')
                                        || trimmed.starts_with('\\')
                                        || trimmed.as_bytes().get(1) == Some(&b':'))
                                {
                                    return Some(trimmed.to_string());
                                }
                            }
                        }
                    }
                }
                if let Some(found) = find_nested_workspace_path(val) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => items.iter().find_map(find_nested_workspace_path),
        _ => None,
    }
}

fn token_value(val: &Value, keys: &[&str]) -> i64 {
    for container in [
        Some(val),
        val.get("usage"),
        val.get("tokens"),
        val.get("token_usage"),
        val.get("tokenUsage"),
        val.get("metrics"),
        val.get("stats"),
    ]
    .into_iter()
    .flatten()
    {
        for key in keys {
            if let Some(v) = container.get(*key) {
                if let Some(n) = v.as_i64() {
                    return n;
                }
                if let Some(s) = v.as_str() {
                    if let Ok(n) = s.parse::<i64>() {
                        return n;
                    }
                }
            }
        }
    }
    0
}

fn extract_content(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    if let Some(s) = value.as_str() {
        return s.to_string();
    }
    if let Some(arr) = value.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                parts.push(s.to_string());
            } else if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                parts.push(t.to_string());
            } else if let Some(t) = item.get("content").and_then(|v| v.as_str()) {
                parts.push(t.to_string());
            }
        }
        return parts.join("\n");
    }
    if let Some(t) = value.get("text").and_then(|v| v.as_str()) {
        return t.to_string();
    }
    if let Some(t) = value.get("content").and_then(|v| v.as_str()) {
        return t.to_string();
    }
    String::new()
}

fn value_to_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn clean_user_request(raw: &str) -> String {
    let mut text = raw.to_string();
    if let (Some(start), Some(end)) = (text.find("<USER_REQUEST>"), text.rfind("</USER_REQUEST>")) {
        if end > start + "<USER_REQUEST>".len() {
            text = text[start + "<USER_REQUEST>".len()..end].to_string();
        }
    }
    for tag in ["ADDITIONAL_METADATA", "USER_SETTINGS_CHANGE"] {
        let open = format!("<{}>", tag);
        let close = format!("</{}>", tag);
        while let Some(start) = text.find(&open) {
            let Some(rel_end) = text[start..].find(&close) else {
                break;
            };
            let end = start + rel_end + close.len();
            text.replace_range(start..end, "");
        }
    }
    text.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::{count, memory_db};

    #[test]
    fn parses_nested_workspace_and_pairs_multiple_pending_tool_results_fifo() {
        let dir = std::env::temp_dir().join(format!(
            "palinex_antigravity_fifo_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = dir.join("conv-fifo").join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let lines = [
            r#"{"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-07-02T10:00:00Z","content":"<USER_REQUEST>Run two tools</USER_REQUEST>","metadata":{"workspace":{"path":"/tmp/synthetic/antigravity"}}}"#,
            r#"{"type":"PLANNER_RESPONSE","created_at":"2026-07-02T10:00:01Z","model":"gemini-4-neon-medium","usage":{"inputTokens":100,"outputTokens":20,"cache_read_input_tokens":5,"cache_creation_input_tokens":3},"content":"Running","tool_calls":[{"id":"call-a","name":"first_tool","args":{}},{"id":"call-b","name":"second_tool","args":{}}]}"#,
            r#"{"type":"GENERIC","created_at":"2026-07-02T10:00:02Z","exit_code":0,"content":"ok"}"#,
            r#"{"type":"GENERIC","created_at":"2026-07-02T10:00:03Z","exit_code":1,"content":"failed"}"#,
        ];
        std::fs::write(logs.join("transcript.jsonl"), lines.join("\n")).unwrap();
        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_antigravity_dir(&mut conn, &dir, &mut summary).unwrap();
        let (cwd, input, output, cache_r): (String, i64, i64, i64) = conn
            .query_row(
                "SELECT cwd, input_tokens, output_tokens, cache_read_tokens FROM sessions WHERE id = 'antigravity:conv-fifo'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(cwd, "/tmp/synthetic/antigravity");
        assert_eq!(input, 100);
        assert_eq!(output, 20);
        assert_eq!(cache_r, 5);
        let (first_err, second_err): (i64, i64) = conn
            .query_row(
                "SELECT (SELECT is_error FROM tool_calls WHERE tool_name='first_tool'), (SELECT is_error FROM tool_calls WHERE tool_name='second_tool')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(first_err, 0);
        assert_eq!(second_err, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn indexes_synthetic_antigravity_transcript_and_skips_full() {
        let dir =
            std::env::temp_dir().join(format!("palinex_antigravity_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = dir.join("conv-001").join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let lines = [
            r#"{"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-07-01T10:00:00Z","content":"<USER_REQUEST>Fix the build pipeline\nsecond line</USER_REQUEST><ADDITIONAL_METADATA>ignore me</ADDITIONAL_METADATA><USER_SETTINGS_CHANGE>ignore settings</USER_SETTINGS_CHANGE>"}"#,
            r#"{"type":"SYSTEM_MESSAGE","created_at":"2026-07-01T10:00:01Z","content":"system noise"}"#,
            r#"{"type":"PLANNER_RESPONSE","created_at":"2026-07-01T10:00:05Z","model":"gemini-4-neon-medium","input_tokens":1000,"cache_read_tokens":200,"output_tokens":150,"content":"Running tests","tool_calls":[{"name":"run_command","args":{"cmd":"cargo test"}}]}"#,
            r#"{"type":"GENERIC","created_at":"2026-07-01T10:00:06Z","exit_code":1,"content":"error: build failed"}"#,
        ];
        std::fs::write(logs.join("transcript.jsonl"), lines.join("\n")).unwrap();
        std::fs::write(
            logs.join("transcript_full.jsonl"),
            r#"{"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-07-01T11:00:00Z","content":"<USER_REQUEST>Should not be indexed</USER_REQUEST>"}"#,
        )
        .unwrap();

        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_antigravity_dir(&mut conn, &dir, &mut summary).unwrap();

        assert!(summary.errors.is_empty(), "errors: {:?}", summary.errors);
        assert_eq!(summary.sessions_indexed, 1);
        assert_eq!(count(&conn, "sessions"), 1);
        assert_eq!(count(&conn, "events"), 4);
        assert_eq!(count(&conn, "events_fts"), 4);
        assert_eq!(count(&conn, "tool_calls"), 1);
        assert_eq!(count(&conn, "model_usage"), 1);

        let (title, model, input, output, cache_r, errors): (
            String,
            String,
            i64,
            i64,
            i64,
            i64,
        ) = conn
            .query_row(
                "SELECT title, primary_model, input_tokens, output_tokens, cache_read_tokens, error_signals
                 FROM sessions WHERE id = 'antigravity:conv-001'",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(title, "Fix the build pipeline");
        assert_eq!(model, "gemini-4-neon-medium");
        assert_eq!(input, 1000);
        assert_eq!(output, 150);
        assert_eq!(cache_r, 200);
        assert_eq!(errors, 1);

        let tool_error: i64 = conn
            .query_row(
                "SELECT is_error FROM tool_calls WHERE tool_name = 'run_command'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tool_error, 1);

        let skipped_full: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM events WHERE content LIKE '%Should not be indexed%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(skipped_full, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
