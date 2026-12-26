use anyhow::Result;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use walkdir::WalkDir;

use super::{
    content_text, file_needs_indexing, mark_file_indexed, persist_parsed_session, ParsedEvent,
    ParsedSession, ScanSummary,
};

pub fn index_pi_dir(conn: &mut Connection, root: &Path, summary: &mut ScanSummary) -> Result<()> {
    for entry in WalkDir::new(root)
        .max_depth(6)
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
        if let Err(e) = index_pi_file(conn, path, summary) {
            summary.errors.push(format!("{}: {}", path.display(), e));
            continue;
        }
        mark_file_indexed(conn, path, "pi", size, mtime)?;
        summary.files_scanned += 1;
    }
    Ok(())
}

fn index_pi_file(conn: &mut Connection, path: &Path, summary: &mut ScanSummary) -> Result<()> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let mut values = Vec::new();
    for line in reader.lines().map_while(|l| l.ok()) {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(t) {
            values.push(v);
        }
    }
    if values.is_empty() {
        return Ok(());
    }

    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let mut session_id = stem.clone();
    let mut cwd: Option<String> = None;
    let mut started_at: Option<String> = None;
    let mut parent: Option<String> = None;
    let mut nodes: HashMap<String, Value> = HashMap::new();
    let mut node_order: Vec<String> = Vec::new();
    let mut last_id: Option<String> = None;

    for val in values {
        let vtype = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if vtype == "session" {
            if let Some(id) = val
                .get("id")
                .or_else(|| val.get("sessionId"))
                .and_then(|v| v.as_str())
            {
                if !id.trim().is_empty() {
                    session_id = id.to_string();
                }
            }
            if let Some(c) = val.get("cwd").and_then(|v| v.as_str()) {
                if !c.trim().is_empty() {
                    cwd = Some(c.to_string());
                }
            }
            if let Some(t) = val
                .get("timestamp")
                .or_else(|| val.get("createdAt"))
                .and_then(|v| v.as_str())
            {
                started_at = Some(t.to_string());
            }
            // The path of the session this one was forked from. File names end
            // with the session id.
            parent = val["parentSession"].as_str().and_then(|p| {
                let name = p.rsplit(['/', '\\']).next()?.strip_suffix(".jsonl")?;
                Some(name.rsplit('_').next().unwrap_or(name).to_string())
            });
            continue;
        }
        let id = val
            .get("id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if let Some(id) = id {
            if !nodes.contains_key(&id) {
                node_order.push(id.clone());
            }
            nodes.insert(id.clone(), val);
            last_id = Some(id);
        }
    }

    // Walk backward from active leaf via parentId, then reverse, dropping abandoned branches.
    let mut chain: Vec<Value> = Vec::new();
    if let Some(mut cur) = last_id {
        for _ in 0..=nodes.len() {
            let Some(node) = nodes.get(&cur) else { break };
            chain.push(node.clone());
            let parent = node
                .get("parentId")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            match parent {
                Some(p) if nodes.contains_key(&p) => cur = p,
                _ => break,
            }
        }
    }
    chain.reverse();

    let mut title: Option<String> = None;
    let mut ended_at: Option<String> = None;
    let mut primary_model: Option<String> = None;
    let mut events: Vec<ParsedEvent> = Vec::new();
    let mut seq = 0i64;

    for node in &chain {
        let vtype = node.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if vtype != "message" {
            continue;
        }
        let msg = node.get("message").unwrap_or(node);
        let raw_role = msg
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or("assistant");
        let role = match raw_role {
            "user" => "user",
            "assistant" => "assistant",
            "tool" | "toolResult" => "tool",
            _ => "assistant",
        };
        let ts = msg
            .get("timestamp")
            .or_else(|| node.get("timestamp"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if let Some(ref t) = ts {
            if started_at.is_none() {
                started_at = Some(t.clone());
            }
            ended_at = Some(t.clone());
        }
        let model = msg
            .get("model")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string());
        if primary_model.is_none() {
            primary_model = model.clone();
        }

        let mut text_parts: Vec<String> = Vec::new();
        let mut notes: Vec<String> = Vec::new();
        let mut thinking: Vec<&str> = Vec::new();
        let mut tool_uses: Vec<(Option<String>, String, String)> = Vec::new();
        let mut tool_result: Option<(Option<String>, String, bool)> = None;
        let msg_result_id = msg
            .get("toolCallId")
            .or_else(|| msg.get("tool_call_id"))
            .or_else(|| msg.get("toolUseId"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());
        let mut is_error = msg
            .get("isError")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        match msg.get("content") {
            Some(Value::String(s)) => text_parts.push(s.clone()),
            Some(Value::Array(arr)) => {
                for block in arr {
                    let btype = block.get("type").and_then(|v| v.as_str()).unwrap_or("");
                    match btype {
                        "thinking" => {
                            let text = block["thinking"].as_str().or(block["text"].as_str());
                            thinking.extend(text.filter(|t| !t.trim().is_empty()));
                        }
                        "image" => notes.push(content_text(block)),
                        "text" => {
                            if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                                text_parts.push(t.to_string());
                            }
                        }
                        "toolCall" | "tool_call" => {
                            let name = block
                                .get("name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("tool")
                                .to_string();
                            let args = block
                                .get("arguments")
                                .or_else(|| block.get("args"))
                                .map(|v| match v {
                                    Value::String(s) => s.clone(),
                                    other => serde_json::to_string(other).unwrap_or_default(),
                                })
                                .unwrap_or_default();
                            let id = block
                                .get("id")
                                .or_else(|| block.get("callId"))
                                .or_else(|| block.get("call_id"))
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())
                                .map(|s| s.to_string());
                            tool_uses.push((id, name, args));
                        }
                        "toolResult" | "tool_result" => {
                            if block
                                .get("isError")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false)
                            {
                                is_error = true;
                            }
                            let id = block
                                .get("toolCallId")
                                .or_else(|| block.get("tool_call_id"))
                                .or_else(|| block.get("toolUseId"))
                                .or_else(|| block.get("callId"))
                                .and_then(|v| v.as_str())
                                .filter(|s| !s.is_empty())
                                .map(|s| s.to_string())
                                .or_else(|| msg_result_id.clone());
                            let out = content_text(&block["content"]);
                            tool_result = Some((id, out, is_error));
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }

        text_parts.append(&mut notes);
        if raw_role == "toolResult" || raw_role == "tool" {
            let (result_id, out) = if let Some((ref id, ref s, _)) = tool_result {
                (id.clone().or_else(|| msg_result_id.clone()), s.clone())
            } else {
                (msg_result_id.clone(), text_parts.join("\n"))
            };
            seq += 1;
            let mut ev = ParsedEvent::new(seq, "tool", "tool_result", out);
            ev.timestamp = ts;
            ev.model = model;
            ev.tool_result_for = result_id;
            ev.is_error = is_error;
            events.push(ev);
            continue;
        }

        let text = text_parts.join("\n");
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

        let usage = msg.get("usage");
        let get_usage = |keys: &[&str]| -> i64 {
            keys.iter()
                .find_map(|k| usage.and_then(|u| u.get(*k)).and_then(|v| v.as_i64()))
                .unwrap_or(0)
        };
        let in_tok = get_usage(&["input", "input_tokens", "inputTokens"]);
        let out_tok = get_usage(&["output", "output_tokens", "outputTokens"]);
        let cache_r = get_usage(&[
            "cacheRead",
            "cache_read",
            "cache_read_tokens",
            "cacheReadTokens",
        ]);
        let cache_w = get_usage(&[
            "cacheWrite",
            "cache_write",
            "cache_write_tokens",
            "cacheWriteTokens",
        ]);

        if !thinking.is_empty() {
            seq += 1;
            let mut ev = ParsedEvent::new(seq, "assistant", "thinking", thinking.join("\n"));
            ev.timestamp = ts.clone();
            ev.model = model.clone();
            events.push(ev);
        }
        let mut usage_pending = (in_tok, out_tok, cache_r, cache_w);
        if !text.trim().is_empty() || tool_uses.is_empty() {
            seq += 1;
            let mut ev = ParsedEvent::new(seq, role, "message", text);
            ev.timestamp = ts.clone();
            ev.model = model.clone();
            ev.input_tokens = in_tok;
            ev.output_tokens = out_tok;
            ev.cache_read_tokens = cache_r;
            ev.cache_write_tokens = cache_w;
            usage_pending = (0, 0, 0, 0);
            events.push(ev);
        }

        for (id, name, args) in tool_uses {
            seq += 1;
            let mut ev = ParsedEvent::new(seq, "assistant", "tool_use", args);
            ev.timestamp = ts.clone();
            ev.model = model.clone();
            ev.tool_name = Some(name);
            ev.tool_call_id = id;
            ev.input_tokens = usage_pending.0;
            ev.output_tokens = usage_pending.1;
            ev.cache_read_tokens = usage_pending.2;
            ev.cache_write_tokens = usage_pending.3;
            usage_pending = (0, 0, 0, 0);
            events.push(ev);
        }
        if let Some((id, out, err)) = tool_result {
            if raw_role != "toolResult" && raw_role != "tool" {
                seq += 1;
                let mut ev = ParsedEvent::new(seq, "tool", "tool_result", out);
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                ev.tool_result_for = id.or_else(|| msg_result_id.clone());
                ev.is_error = err;
                events.push(ev);
            }
        }
    }

    if events.is_empty() {
        return Ok(());
    }

    let mut session = ParsedSession::new(format!("pi:{session_id}"), "pi");
    session.file_path = Some(path.to_string_lossy().to_string());
    session.title = title;
    session.cwd = cwd;
    session.parent = parent.map(|id| (format!("pi:{id}"), "fork"));
    session.primary_model = primary_model;
    session.started_at = started_at;
    session.ended_at = ended_at;
    session.events = events;

    persist_parsed_session(conn, session, summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::{count, memory_db};

    #[test]
    fn walks_tree_branch_and_ignores_abandoned_branch() {
        let dir = std::env::temp_dir().join(format!("palinex_pi_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("session-001.jsonl");
        let lines = [
            r#"{"type":"session","id":"pi-001","cwd":"/tmp/synthetic-pi","timestamp":"2026-03-01T08:00:00Z"}"#,
            r#"{"type":"message","id":"n1","parentId":null,"timestamp":"2026-03-01T08:00:01Z","message":{"role":"user","content":"Add tests"}}"#,
            r#"{"type":"message","id":"n2","parentId":"n1","timestamp":"2026-03-01T08:00:02Z","message":{"role":"assistant","model":"claude-sonnet-4","content":[{"type":"toolCall","id":"call-pi-1","name":"bash","arguments":{"cmd":"cargo test"}}],"usage":{"input":150,"output":30,"cacheRead":10,"cacheWrite":5}}}"#,
            r#"{"type":"message","id":"n3","parentId":"n2","timestamp":"2026-03-01T08:00:03Z","message":{"role":"toolResult","toolCallId":"call-pi-1","isError":true,"content":"test failed"}}"#,
            r#"{"type":"message","id":"n4-abandoned","parentId":"n2","timestamp":"2026-03-01T08:00:04Z","message":{"role":"assistant","content":"abandoned branch text"}}"#,
            r#"{"type":"message","id":"n5","parentId":"n3","timestamp":"2026-03-01T08:00:05Z","message":{"role":"assistant","content":"No, that's wrong, revert"}}"#,
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();

        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_pi_dir(&mut conn, &dir, &mut summary).unwrap();

        assert_eq!(summary.sessions_indexed, 1);
        assert_eq!(count(&conn, "sessions"), 1);
        assert_eq!(count(&conn, "events"), 4);
        assert_eq!(count(&conn, "events_fts"), 4);
        assert_eq!(count(&conn, "tool_calls"), 1);
        assert_eq!(count(&conn, "model_usage"), 1);

        let abandoned: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM events WHERE content LIKE '%abandoned%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(abandoned, 0);

        let (tokens, errors): (i64, i64) = conn
            .query_row(
                "SELECT input_tokens, error_signals FROM sessions WHERE id = 'pi:pi-001'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(tokens, 150);
        assert_eq!(errors, 1);

        let tool_error: i64 = conn
            .query_row(
                "SELECT is_error FROM tool_calls WHERE tool_name = 'bash'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tool_error, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
