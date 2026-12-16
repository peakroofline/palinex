use anyhow::Result;
use rusqlite::Connection;
use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use walkdir::WalkDir;

use super::{
    file_needs_indexing, mark_file_indexed, persist_parsed_session, ParsedEvent, ParsedSession,
    ScanSummary,
};

pub fn index_codex_dir(
    conn: &mut Connection,
    root: &Path,
    summary: &mut ScanSummary,
) -> Result<()> {
    for entry in WalkDir::new(root)
        .max_depth(5)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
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

        if let Err(e) = index_codex_file(conn, path, summary) {
            summary.errors.push(format!("{}: {}", path.display(), e));
            continue;
        }

        mark_file_indexed(conn, path, "codex_cli", size, mtime)?;
        summary.files_scanned += 1;
    }
    Ok(())
}

fn index_codex_file(conn: &mut Connection, path: &Path, summary: &mut ScanSummary) -> Result<()> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);

    let file_stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let session_id = format!("codex:{file_stem}");
    let mut title: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut started_at: Option<String> = None;
    let mut ended_at: Option<String> = None;
    let mut primary_model: Option<String> = None;
    let mut events: Vec<ParsedEvent> = Vec::new();

    for (idx, line_res) in reader.lines().enumerate() {
        let Ok(line) = line_res else { continue };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let ts = val
            .get("timestamp")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if let Some(ref t) = ts {
            if started_at.is_none() {
                started_at = Some(t.clone());
            }
            ended_at = Some(t.clone());
        }

        let rec_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let payload = val.get("payload").unwrap_or(&val);

        if rec_type == "session_meta" || rec_type == "turn_context" {
            if cwd.is_none() {
                if let Some(c) = payload.get("cwd").and_then(|v| v.as_str()) {
                    cwd = Some(c.to_string());
                }
            }
            if let Some(m) = payload.get("model").and_then(|v| v.as_str()) {
                if !m.trim().is_empty() {
                    primary_model = Some(m.to_string());
                }
            }
            continue;
        }

        if rec_type == "event_msg" {
            let ptype = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if ptype == "token_count" {
                let info = payload.get("info").and_then(|i| i.get("last_token_usage"));
                let in_tok = info
                    .and_then(|u| u.get("input_tokens"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                let out_tok = info
                    .and_then(|u| u.get("output_tokens"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                let cache_r = info
                    .and_then(|u| u.get("cached_input_tokens"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0);
                if in_tok > 0 || out_tok > 0 || cache_r > 0 {
                    if let Some(last) = events.last_mut() {
                        last.input_tokens += in_tok;
                        last.output_tokens += out_tok;
                        last.cache_read_tokens += cache_r;
                        if last.model.is_none() {
                            last.model = primary_model.clone();
                        }
                    } else {
                        let mut ev = ParsedEvent::new((idx + 1) as i64, "system", "meta", "");
                        ev.timestamp = ts.clone();
                        ev.model = primary_model.clone();
                        ev.input_tokens = in_tok;
                        ev.output_tokens = out_tok;
                        ev.cache_read_tokens = cache_r;
                        events.push(ev);
                    }
                }
            }
            continue;
        }

        if rec_type == "response_item" {
            let ptype = payload.get("type").and_then(|v| v.as_str()).unwrap_or("");
            if ptype == "message" {
                let role = payload
                    .get("role")
                    .and_then(|v| v.as_str())
                    .unwrap_or("assistant")
                    .to_string();
                let text = extract_codex_text(payload.get("content"));
                if role == "user" && title.is_none() && !text.trim().is_empty() {
                    title = Some(
                        text.lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(120)
                            .collect(),
                    );
                }
                let mut ev = ParsedEvent::new(
                    (idx + 1) as i64,
                    &role,
                    "message",
                    text.chars().take(16_000).collect::<String>(),
                );
                ev.timestamp = ts;
                ev.model = primary_model.clone();
                events.push(ev);
            } else if ptype == "function_call" || ptype == "custom_tool_call" {
                let tname = payload
                    .get("name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let args = payload
                    .get("arguments")
                    .or_else(|| payload.get("input"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let call_id = payload
                    .get("call_id")
                    .or_else(|| payload.get("callId"))
                    .or_else(|| payload.get("tool_use_id"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                let mut ev = ParsedEvent::new(
                    (idx + 1) as i64,
                    "assistant",
                    "tool_use",
                    args.chars().take(4_000).collect::<String>(),
                );
                ev.timestamp = ts;
                ev.model = primary_model.clone();
                ev.tool_name = Some(tname);
                ev.tool_call_id = call_id;
                events.push(ev);
            } else if ptype == "function_call_output" || ptype == "custom_tool_call_output" {
                let out_str = payload.get("output").and_then(|v| v.as_str()).unwrap_or("");
                let is_err = out_str.contains("Exit code: 1")
                    || out_str.contains("error:")
                    || out_str.contains("Traceback");
                let call_id = payload
                    .get("call_id")
                    .or_else(|| payload.get("callId"))
                    .or_else(|| payload.get("tool_use_id"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                let mut ev = ParsedEvent::new(
                    (idx + 1) as i64,
                    "tool",
                    "tool_result",
                    out_str.chars().take(4_000).collect::<String>(),
                );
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

    let mut session = ParsedSession::new(session_id, "codex_cli");
    session.file_path = Some(path.to_string_lossy().to_string());
    session.title = title.or_else(|| Some(format!("Codex {file_stem}")));
    session.cwd = cwd;
    session.primary_model = primary_model;
    session.started_at = started_at;
    session.ended_at = ended_at;
    session.events = events;

    persist_parsed_session(conn, session, summary)
}

fn extract_codex_text(content: Option<&Value>) -> String {
    let Some(c) = content else {
        return String::new();
    };
    if let Some(s) = c.as_str() {
        return s.to_string();
    }
    let mut parts = Vec::new();
    if let Some(arr) = c.as_array() {
        for item in arr {
            if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                parts.push(t.to_string());
            }
        }
    }
    parts.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::{count, memory_db};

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
        assert_eq!(tokens, 200);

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
