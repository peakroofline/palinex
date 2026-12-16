use anyhow::Result;
use rusqlite::Connection;
use serde_json::Value;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use walkdir::WalkDir;

use super::{
    file_needs_indexing, mark_file_indexed, normalize_model_name, persist_parsed_session,
    ParsedEvent, ParsedSession, ScanSummary,
};

pub fn index_claude_dir(
    conn: &mut Connection,
    root: &Path,
    summary: &mut ScanSummary,
) -> Result<()> {
    for entry in WalkDir::new(root)
        .max_depth(3)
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

        if let Err(e) = index_claude_file(conn, path, summary) {
            summary.errors.push(format!("{}: {}", path.display(), e));
            continue;
        }

        mark_file_indexed(conn, path, "claude_code", size, mtime)?;
        summary.files_scanned += 1;
    }
    Ok(())
}

fn index_claude_file(conn: &mut Connection, path: &Path, summary: &mut ScanSummary) -> Result<()> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);

    let file_stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let mut session_id = format!("claude:{file_stem}");
    let mut title: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut started_at: Option<String> = None;
    let mut ended_at: Option<String> = None;
    let mut primary_model: Option<String> = None;
    let mut events: Vec<ParsedEvent> = Vec::new();
    let mut seq = 0i64;

    for line_res in reader.lines() {
        let Ok(line) = line_res else { continue };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        if let Some(sid) = val.get("sessionId").and_then(|v| v.as_str()) {
            if !sid.is_empty() {
                session_id = format!("claude:{sid}");
            }
        }
        if title.is_none() {
            if let Some(t) = val.get("customTitle").and_then(|v| v.as_str()) {
                if !t.trim().is_empty() {
                    title = Some(t.trim().to_string());
                }
            }
        }
        if cwd.is_none() {
            if let Some(c) = val.get("cwd").and_then(|v| v.as_str()) {
                if !c.trim().is_empty() {
                    cwd = Some(c.trim().to_string());
                }
            }
        }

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
        if rec_type != "user" && rec_type != "assistant" {
            continue;
        }

        let msg = val.get("message").unwrap_or(&val);
        let model = msg
            .get("model")
            .and_then(|v| v.as_str())
            .and_then(normalize_model_name);
        if primary_model.is_none() {
            if let Some(ref m) = model {
                primary_model = Some(m.clone());
            }
        }

        let usage = msg.get("usage");
        let in_tok = usage
            .and_then(|u| u.get("input_tokens"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let out_tok = usage
            .and_then(|u| u.get("output_tokens"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let cache_r = usage
            .and_then(|u| u.get("cache_read_input_tokens"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let cache_w = usage
            .and_then(|u| u.get("cache_creation_input_tokens"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);

        let (text_content, tool_uses, tool_results) = extract_claude_content(msg.get("content"));
        let has_tool_uses = !tool_uses.is_empty();
        let has_tool_results = !tool_results.is_empty();
        let mut usage_pending = (in_tok, out_tok, cache_r, cache_w);

        if rec_type == "user" && title.is_none() && !text_content.trim().is_empty() {
            let first_line = text_content.lines().next().unwrap_or("").trim();
            if !first_line.is_empty() {
                title = Some(first_line.chars().take(120).collect());
            }
        }

        if rec_type == "assistant" {
            if !text_content.trim().is_empty() || (!has_tool_uses && !has_tool_results) {
                seq += 1;
                let mut ev = ParsedEvent::new(
                    seq,
                    "assistant",
                    "message",
                    text_content.chars().take(16_000).collect::<String>(),
                );
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                ev.input_tokens = usage_pending.0;
                ev.output_tokens = usage_pending.1;
                ev.cache_read_tokens = usage_pending.2;
                ev.cache_write_tokens = usage_pending.3;
                usage_pending = (0, 0, 0, 0);
                events.push(ev);
            }
            for tool in tool_uses {
                seq += 1;
                let mut ev = ParsedEvent::new(
                    seq,
                    "assistant",
                    "tool_use",
                    tool.args.chars().take(4_000).collect::<String>(),
                );
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                ev.tool_name = Some(tool.name);
                ev.tool_call_id = tool.id;
                ev.input_tokens = usage_pending.0;
                ev.output_tokens = usage_pending.1;
                ev.cache_read_tokens = usage_pending.2;
                ev.cache_write_tokens = usage_pending.3;
                usage_pending = (0, 0, 0, 0);
                events.push(ev);
            }
            for result in tool_results {
                seq += 1;
                let mut ev = ParsedEvent::new(
                    seq,
                    "assistant",
                    "tool_result",
                    result.content.chars().take(4_000).collect::<String>(),
                );
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                ev.tool_result_for = result.tool_use_id;
                ev.is_error = result.is_error;
                ev.input_tokens = usage_pending.0;
                ev.output_tokens = usage_pending.1;
                ev.cache_read_tokens = usage_pending.2;
                ev.cache_write_tokens = usage_pending.3;
                usage_pending = (0, 0, 0, 0);
                events.push(ev);
            }
        } else {
            for result in tool_results {
                seq += 1;
                let mut ev = ParsedEvent::new(
                    seq,
                    "user",
                    "tool_result",
                    result.content.chars().take(4_000).collect::<String>(),
                );
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                ev.tool_result_for = result.tool_use_id;
                ev.is_error = result.is_error;
                ev.input_tokens = usage_pending.0;
                ev.output_tokens = usage_pending.1;
                ev.cache_read_tokens = usage_pending.2;
                ev.cache_write_tokens = usage_pending.3;
                usage_pending = (0, 0, 0, 0);
                events.push(ev);
            }
            if !text_content.trim().is_empty() || (!has_tool_results && !has_tool_uses) {
                seq += 1;
                let mut ev = ParsedEvent::new(
                    seq,
                    "user",
                    "message",
                    text_content.chars().take(16_000).collect::<String>(),
                );
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                ev.input_tokens = usage_pending.0;
                ev.output_tokens = usage_pending.1;
                ev.cache_read_tokens = usage_pending.2;
                ev.cache_write_tokens = usage_pending.3;
                events.push(ev);
            }
            for tool in tool_uses {
                seq += 1;
                let mut ev = ParsedEvent::new(
                    seq,
                    "assistant",
                    "tool_use",
                    tool.args.chars().take(4_000).collect::<String>(),
                );
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                ev.tool_name = Some(tool.name);
                ev.tool_call_id = tool.id;
                events.push(ev);
            }
        }
    }

    if events.is_empty() {
        return Ok(());
    }

    let mut session = ParsedSession::new(session_id, "claude_code");
    session.file_path = Some(path.to_string_lossy().to_string());
    session.title = title.or_else(|| Some(format!("Session {file_stem}")));
    session.cwd = cwd;
    session.primary_model = primary_model;
    session.started_at = started_at;
    session.ended_at = ended_at;
    session.events = events;

    persist_parsed_session(conn, session, summary)
}

struct ClaudeToolUse {
    id: Option<String>,
    name: String,
    args: String,
}

struct ClaudeToolResult {
    tool_use_id: Option<String>,
    is_error: bool,
    content: String,
}

fn extract_claude_content(
    content: Option<&Value>,
) -> (String, Vec<ClaudeToolUse>, Vec<ClaudeToolResult>) {
    let mut text_parts = Vec::new();
    let mut tools = Vec::new();
    let mut results = Vec::new();

    let Some(c) = content else {
        return (String::new(), tools, results);
    };

    if let Some(s) = c.as_str() {
        return (s.to_string(), tools, results);
    }

    if let Some(arr) = c.as_array() {
        for block in arr {
            let btype = block.get("type").and_then(|v| v.as_str()).unwrap_or("");
            match btype {
                "text" => {
                    if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                        text_parts.push(t.to_string());
                    }
                }
                "tool_use" => {
                    let name = block
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let id = block
                        .get("id")
                        .or_else(|| block.get("tool_use_id"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string());
                    let args = block
                        .get("input")
                        .or_else(|| block.get("arguments"))
                        .map(value_to_text)
                        .unwrap_or_default();
                    tools.push(ClaudeToolUse { id, name, args });
                }
                "tool_result" => {
                    let is_error = block
                        .get("is_error")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false);
                    let tool_use_id = block
                        .get("tool_use_id")
                        .or_else(|| block.get("toolUseId"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string());
                    let content = match block.get("content") {
                        Some(Value::String(s)) => s.chars().take(1000).collect(),
                        Some(Value::Array(arr)) => arr
                            .iter()
                            .filter_map(|b| b.get("text").and_then(|v| v.as_str()))
                            .collect::<Vec<_>>()
                            .join("\n"),
                        Some(other) => value_to_text(other).chars().take(1000).collect(),
                        None => String::new(),
                    };
                    results.push(ClaudeToolResult {
                        tool_use_id,
                        is_error,
                        content,
                    });
                }
                _ => {}
            }
        }
    }

    (text_parts.join("\n"), tools, results)
}

fn value_to_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::{count, memory_db};

    #[test]
    fn indexes_synthetic_claude_jsonl() {
        let dir = std::env::temp_dir().join(format!("palinex_claude_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sess-001.jsonl");
        let lines = [
            r#"{"type":"user","sessionId":"sess-001","cwd":"/tmp/synthetic-repo","timestamp":"2026-01-02T10:00:00Z","message":{"role":"user","content":"Add a greeting function"}}"#,
            r#"{"type":"assistant","sessionId":"sess-001","timestamp":"2026-01-02T10:00:05Z","message":{"role":"assistant","model":"claude-sonnet-4","content":[{"type":"tool_use","id":"toolu_1","name":"Read","input":{"path":"a.txt"}}],"usage":{"input_tokens":100,"output_tokens":50,"cache_read_input_tokens":10,"cache_creation_input_tokens":5}}}"#,
            r#"{"type":"user","sessionId":"sess-001","timestamp":"2026-01-02T10:00:06Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","is_error":true,"content":"file not found"}]}}"#,
            r#"{"type":"assistant","sessionId":"sess-001","timestamp":"2026-01-02T10:00:10Z","message":{"role":"assistant","model":"claude-sonnet-4","content":[{"type":"text","text":"I read the wrong file, let me fix it."}],"usage":{"input_tokens":120,"output_tokens":80}}}"#,
            r#"{"type":"user","sessionId":"sess-001","timestamp":"2026-01-02T10:01:00Z","message":{"role":"user","content":"No, that's wrong, revert it"}}"#,
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();

        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_claude_dir(&mut conn, &dir, &mut summary).unwrap();

        assert_eq!(summary.sessions_indexed, 1);
        assert_eq!(summary.events_indexed, 5);
        assert_eq!(count(&conn, "sessions"), 1);
        assert_eq!(count(&conn, "events"), 5);
        assert_eq!(count(&conn, "events_fts"), 5);
        assert_eq!(count(&conn, "tool_calls"), 1);
        assert_eq!(count(&conn, "model_usage"), 1);

        let (corrections, errors, tools): (i64, i64, i64) = conn
            .query_row(
                "SELECT correction_signals, error_signals, tool_call_count FROM sessions WHERE id = 'claude:sess-001'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(corrections, 1);
        assert_eq!(errors, 1);
        assert_eq!(tools, 1);

        let tool_error: i64 = conn
            .query_row(
                "SELECT is_error FROM tool_calls WHERE tool_name = 'Read'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tool_error, 1);

        let hit: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM events_fts WHERE events_fts MATCH 'greeting'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hit, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn attributes_only_matching_claude_tool_result_ids() {
        let dir =
            std::env::temp_dir().join(format!("palinex_claude_attr_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sess-attr.jsonl");
        let lines = [
            r#"{"type":"assistant","sessionId":"sess-attr","timestamp":"2026-01-02T10:00:00Z","message":{"role":"assistant","model":"claude-sonnet-4","content":[{"type":"tool_use","id":"call-a","name":"Read","input":{}},{"type":"tool_use","id":"call-b","name":"Bash","input":{"command":"false"}}]}}"#,
            r#"{"type":"user","sessionId":"sess-attr","timestamp":"2026-01-02T10:00:01Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"call-b","is_error":true,"content":"failed"},{"type":"tool_result","tool_use_id":"unmatched","is_error":true,"content":"orphan"}]}}"#,
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();
        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_claude_dir(&mut conn, &dir, &mut summary).unwrap();
        let read_err: i64 = conn
            .query_row(
                "SELECT is_error FROM tool_calls WHERE tool_name = 'Read'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let bash_err: i64 = conn
            .query_row(
                "SELECT is_error FROM tool_calls WHERE tool_name = 'Bash'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(read_err, 0);
        assert_eq!(bash_err, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
