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
    let mut cumulative_tokens = (0i64, 0i64, 0i64);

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
                let info = payload.get("info");
                let last = info.and_then(|i| i.get("last_token_usage"));
                let total = info.and_then(|i| i.get("total_token_usage"));
                let token_field = |u: Option<&Value>, keys: &[&str]| -> i64 {
                    keys.iter()
                        .find_map(|k| u.and_then(|v| v.get(*k)).and_then(|v| v.as_i64()))
                        .unwrap_or(0)
                };
                let mut in_tok = token_field(last, &["input_tokens"]);
                let mut out_tok = token_field(last, &["output_tokens"]);
                let mut cache_r = token_field(last, &["cached_input_tokens"]);
                if let Some(total) = total {
                    let t_in = token_field(Some(total), &["input_tokens"]);
                    let t_out = token_field(Some(total), &["output_tokens"]);
                    let t_cr = token_field(Some(total), &["cached_input_tokens"]);
                    if last.is_none() {
                        // Cumulative-only counters: use positive deltas only.
                        in_tok = (t_in - cumulative_tokens.0).max(0);
                        out_tok = (t_out - cumulative_tokens.1).max(0);
                        cache_r = (t_cr - cumulative_tokens.2).max(0);
                    }
                    cumulative_tokens = (t_in, t_out, t_cr);
                } else if last.is_some() {
                    cumulative_tokens.0 += in_tok;
                    cumulative_tokens.1 += out_tok;
                    cumulative_tokens.2 += cache_r;
                }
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
                let is_err = codex_output_is_error(payload, out_str);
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
        assert_eq!(input, 150);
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
