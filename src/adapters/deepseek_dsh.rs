use anyhow::Result;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use walkdir::WalkDir;

use super::{
    content_text, file_needs_indexing, fingerprint_changed, mark_file_indexed,
    mark_fingerprint_indexed, mark_fingerprint_status, open_external_sqlite_readonly,
    persist_parsed_session, sqlite_fingerprint, table_columns, table_exists, ParsedEvent,
    ParsedSession, ScanSummary,
};

pub fn index_dsh_dir(conn: &mut Connection, root: &Path, summary: &mut ScanSummary) -> Result<()> {
    if root.is_file() {
        return index_dsh_path(conn, root, summary);
    }
    if !root.exists() {
        return Ok(());
    }
    for entry in WalkDir::new(root)
        .max_depth(5)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_lowercase();
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
        let is_jsonl = ext == "jsonl";
        let is_zstd = name.ends_with(".jsonl.zstd") || name.ends_with(".jsonl.zst");
        let is_sqlite = ext == "sqlite" || ext == "sqlite3" || ext == "db";
        if !(is_jsonl || is_zstd || is_sqlite) {
            continue;
        }
        if let Err(e) = index_dsh_path(conn, path, summary) {
            let message = e.to_string();
            let path_str = path.display().to_string();
            if message.contains(&path_str) {
                summary.errors.push(message);
            } else {
                summary.errors.push(format!("{path_str}: {message}"));
            }
        }
    }
    Ok(())
}

fn index_dsh_path(conn: &mut Connection, path: &Path, summary: &mut ScanSummary) -> Result<()> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();
    if name.ends_with(".sqlite") || name.ends_with(".sqlite3") || name.ends_with(".db") {
        return index_dsh_sqlite(conn, path, summary);
    }
    let (needs, size, mtime) = file_needs(conn, path)?;
    if !needs {
        summary.files_skipped += 1;
        return Ok(());
    }
    let key = path.to_string_lossy().to_string();
    match index_dsh_jsonl_file(conn, path, summary) {
        Ok(false) if size > 0 => {
            let message = format!(
                "unsupported dsh record format: {} produced 0 events",
                path.display()
            );
            mark_fingerprint_status(conn, &key, "deepseek_dsh", size, mtime, "error")?;
            return Err(anyhow::anyhow!(message));
        }
        Ok(_) => {}
        Err(e) => {
            mark_fingerprint_status(conn, &key, "deepseek_dsh", size, mtime, "error")?;
            return Err(e);
        }
    }
    mark_file_indexed(conn, path, "deepseek_dsh", size, mtime)?;
    summary.files_scanned += 1;
    Ok(())
}

fn file_needs(conn: &Connection, path: &Path) -> Result<(bool, i64, i64)> {
    file_needs_indexing(conn, path)
}

fn index_dsh_sqlite(conn: &mut Connection, path: &Path, summary: &mut ScanSummary) -> Result<()> {
    let key = path.to_string_lossy().to_string();
    let (size, mtime) = sqlite_fingerprint(path);
    if !fingerprint_changed(conn, &key, size, mtime)? {
        summary.files_skipped += 1;
        return Ok(());
    }

    let ext = open_external_sqlite_readonly(path)?;

    // Session metadata (best effort).
    let mut metas: BTreeMap<String, ParsedSession> = BTreeMap::new();
    for table in ["sessions", "session", "chats", "conversations"] {
        if !table_exists(&ext, table)? {
            continue;
        }
        let cols = table_columns(&ext, table)?;
        if !cols.iter().any(|c| c == "id") {
            continue;
        }
        let mut stmt = ext.prepare(&format!("SELECT * FROM \"{}\"", table))?;
        let mut rows = stmt.query([])?;
        let col_names: Vec<String> = rows
            .as_ref()
            .map(|s| s.column_names().iter().map(|c| c.to_string()).collect())
            .unwrap_or_default();
        while let Some(row) = rows.next()? {
            let id = get_text(row, &col_names, &["id", "session_id"])
                .unwrap_or_else(|| format!("row-{}", row.get::<_, i64>(0).unwrap_or(0)));
            if id.is_empty() {
                continue;
            }
            let mut s = ParsedSession::new(format!("dsh:{id}"), "deepseek_dsh");
            s.file_path = Some(key.clone());
            s.title = get_text(row, &col_names, &["title", "name"]);
            s.cwd = get_text(
                row,
                &col_names,
                &["cwd", "directory", "workspace", "project_path"],
            );
            s.primary_model = get_text(row, &col_names, &["model", "model_name"]);
            s.started_at = get_text(
                row,
                &col_names,
                &["created_at", "createdAt", "started_at", "time_created"],
            );
            s.ended_at = get_text(row, &col_names, &["updated_at", "updatedAt", "ended_at"]);
            metas.insert(id, s);
        }
        break;
    }

    let tables: Vec<String> = super::list_user_tables(&ext)?;
    let mut any = false;
    for table in tables {
        if [
            "sessions",
            "session",
            "chats",
            "conversations",
            "sqlite_sequence",
        ]
        .contains(&table.as_str())
        {
            continue;
        }
        let cols = match table_columns(&ext, &table) {
            Ok(c) => c,
            Err(_) => continue,
        };
        let has_role = cols
            .iter()
            .any(|c| c == "role" || c == "type" || c == "kind");
        let has_content = cols
            .iter()
            .any(|c| c == "content" || c == "text" || c == "message" || c == "body" || c == "data");
        if !has_role || !has_content {
            continue;
        }
        let mut stmt = ext.prepare(&format!("SELECT * FROM \"{}\" ORDER BY rowid ASC", table))?;
        let mut rows = stmt.query([])?;
        let col_names: Vec<String> = rows
            .as_ref()
            .map(|s| s.column_names().iter().map(|c| c.to_string()).collect())
            .unwrap_or_default();
        let mut seq_by_session: BTreeMap<String, i64> = BTreeMap::new();
        while let Some(row) = rows.next()? {
            let sid = get_text(
                row,
                &col_names,
                &[
                    "session_id",
                    "sessionId",
                    "chat_id",
                    "conversation_id",
                    "session",
                ],
            )
            .unwrap_or_else(|| "default".to_string());
            let seq = seq_by_session.entry(sid.clone()).or_insert(0);
            let role_raw = get_text(row, &col_names, &["role", "type", "kind"]).unwrap_or_default();
            let content_raw = get_text(
                row,
                &col_names,
                &["content", "text", "message", "body", "data"],
            )
            .unwrap_or_default();
            let (role, text) = normalize_role_content(&role_raw, &content_raw);
            let thinking = serde_json::from_str::<Value>(&content_raw)
                .map(|v| thinking_text(&v))
                .unwrap_or_default();
            if !thinking.is_empty() {
                *seq += 1;
            }
            let thinking_seq = *seq;
            *seq += 1;
            let ev_seq = *seq;
            let mut ev = ParsedEvent::new(
                ev_seq,
                &role,
                if role == "tool" {
                    "tool_result"
                } else {
                    "message"
                },
                text,
            );
            ev.timestamp = get_text(
                row,
                &col_names,
                &["timestamp", "created_at", "time", "createdAt"],
            );
            ev.model = get_text(row, &col_names, &["model", "model_name"]);
            ev.tool_name = get_text(row, &col_names, &["tool_name", "tool", "name"])
                .filter(|_| role_raw.to_lowercase().contains("tool"));
            let call_id = get_text(
                row,
                &col_names,
                &["tool_call_id", "call_id", "callId", "toolCallId"],
            );
            if ev.event_type == "tool_result" {
                ev.tool_result_for = call_id;
            } else if ev.event_type == "tool_use" {
                ev.tool_call_id = call_id;
            }
            ev.is_error = get_text(row, &col_names, &["status", "error"])
                .map(|s| {
                    let l = s.to_lowercase();
                    l.contains("error") || l == "failed" || l == "1" || l == "true"
                })
                .unwrap_or(false)
                || cols.iter().any(|c| c == "is_error")
                    && row
                        .get::<_, Option<i64>>("is_error")
                        .ok()
                        .flatten()
                        .unwrap_or(0)
                        != 0;
            ev.input_tokens = get_i64(row, &col_names, &["input_tokens", "inputTokens"]);
            ev.output_tokens = get_i64(row, &col_names, &["output_tokens", "outputTokens"]);
            ev.cache_read_tokens =
                get_i64(row, &col_names, &["cache_read_tokens", "cached_tokens"]);

            let entry = metas.entry(sid.clone()).or_insert_with(|| {
                let mut s = ParsedSession::new(format!("dsh:{sid}"), "deepseek_dsh");
                s.file_path = Some(key.clone());
                s
            });
            if !thinking.is_empty() {
                let mut tev = ParsedEvent::new(thinking_seq, "assistant", "thinking", thinking);
                tev.timestamp = ev.timestamp.clone();
                tev.model = ev.model.clone();
                entry.events.push(tev);
            }
            entry.events.push(ev);
            any = true;
        }
    }

    for (_, mut s) in metas {
        if s.events.is_empty() {
            continue;
        }
        if s.title.is_none() {
            s.title = s
                .events
                .iter()
                .find(|e| e.role == "user" && !e.content.trim().is_empty())
                .map(|e| {
                    e.content
                        .lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(120)
                        .collect()
                });
        }
        persist_parsed_session(conn, s, summary)?;
    }
    let _ = any;
    mark_fingerprint_indexed(conn, &key, "deepseek_dsh", size, mtime)?;
    summary.files_scanned += 1;
    Ok(())
}

struct DshToolCall {
    name: String,
    args: String,
    call_id: Option<String>,
}

/// Returns whether the format is known. A session without messages is.
fn index_dsh_jsonl_file(
    conn: &mut Connection,
    path: &Path,
    summary: &mut ScanSummary,
) -> Result<bool> {
    let values = read_dsh_values(path)?;
    if values.is_empty() {
        return Ok(false);
    }
    let header = values.iter().find(|v| v["type"] == "session");
    let header_id = header
        .and_then(|h| h["id"].as_str())
        .filter(|id| !id.trim().is_empty());
    let parent = header
        .and_then(|h| h["parentSession"].as_str())
        .filter(|id| !id.trim().is_empty());
    let kind = match header {
        Some(h) if h["origin"] == "subagent" => "subagent",
        _ => "fork",
    };
    // A fork starts with a copy of its parent. The parent already counts the
    // tokens of that part.
    let copied = values
        .iter()
        .position(|v| v["type"] == "session/end-seed" && v["data"]["inherited"] == true)
        .filter(|_| parent.is_some())
        .unwrap_or(0);
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let mut session_id = stem.clone();
    let mut title: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut started_at: Option<String> = None;
    let mut ended_at: Option<String> = None;
    let mut primary_model: Option<String> = None;
    let mut events: Vec<ParsedEvent> = Vec::new();
    let mut seq = 0i64;
    // A call is in the reply and in a record of its own.
    let mut seen_calls: HashSet<String> = HashSet::new();
    let mut seen_results: HashSet<String> = HashSet::new();

    for (index, val) in values.iter().enumerate() {
        let record = val["type"].as_str().unwrap_or("");
        // Pieces of a reply while it streams, and replies that failed and were
        // asked for again. The complete reply has a record of its own.
        if record.ends_with("-chunks") || matches!(record, "assistant/chunk" | "assistant/attempt")
        {
            continue;
        }
        let nodes = collect_dsh_nodes(val);
        if nodes.is_empty() {
            continue;
        }

        match header_id {
            Some(id) => session_id = id.to_string(),
            None => session_id = find_dsh_session_id(&nodes).unwrap_or(session_id),
        }
        if cwd.is_none() {
            cwd = find_dsh_string(
                &nodes,
                &[
                    "cwd",
                    "working_directory",
                    "workingDirectory",
                    "workspace",
                    "project_path",
                    "projectPath",
                ],
            );
        }
        if title.is_none() {
            title = find_dsh_string(
                &nodes,
                &["title", "session_title", "sessionTitle", "summary"],
            )
            .filter(|t| !t.trim().is_empty())
            .map(|t| t.chars().take(120).collect());
        }
        let record_ts = find_dsh_timestamp(&nodes);
        if let Some(ref ts) = record_ts {
            if started_at.is_none() {
                started_at = Some(ts.clone());
            }
            ended_at = Some(ts.clone());
        }

        let model = find_dsh_model(&nodes);
        if primary_model.is_none() {
            primary_model = model.clone();
        }

        let content = find_dsh_content(&nodes);
        let usage = if index < copied {
            (0, 0, 0, 0)
        } else {
            find_dsh_usage(&nodes)
        };
        let mut tool_calls = collect_dsh_tool_calls(&nodes);

        // Calls that a script made from inside another tool.
        if record.starts_with("tool/code-dispatch") {
            let data = &val["data"];
            let start = record.ends_with("-start");
            let mut ev = if start {
                let args = value_to_text(&data["arguments"]);
                ParsedEvent::new(seq + 1, "assistant", "tool_use", args)
            } else {
                let output = content_text(&data["content"]);
                ParsedEvent::new(seq + 1, "tool", "tool_result", output)
            };
            let id = data["subCallId"].as_str().map(str::to_string);
            if start {
                ev.tool_name = Some(data["name"].as_str().unwrap_or("tool").to_string());
                ev.tool_call_id = id;
            } else {
                ev.tool_result_for = id;
                ev.is_error = data["isError"] == true;
            }
            ev.timestamp = record_ts;
            seq += 1;
            events.push(ev);
            continue;
        }

        let classified = match record {
            // The message inside has the role of a user.
            "tool/result" => Some(("tool".to_string(), "tool_result".to_string())),
            "compaction/summary" => Some(("assistant".to_string(), "usage".to_string())),
            _ => classify_dsh_record(&nodes, !tool_calls.is_empty()),
        };
        let Some((role, event_type)) = classified else {
            continue;
        };

        if role == "user" && title.is_none() && !content.trim().is_empty() {
            title = Some(
                content
                    .lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(120)
                    .collect(),
            );
        }

        if event_type == "tool_use" {
            if tool_calls.is_empty() {
                let name = find_dsh_tool_name(&nodes).unwrap_or_else(|| "tool".to_string());
                let args = find_dsh_tool_args(&nodes, &content);
                let call_id = find_dsh_call_id(&nodes, true);
                tool_calls.push(DshToolCall {
                    name,
                    args,
                    call_id,
                });
            }
            for tc in tool_calls {
                if !is_new(&mut seen_calls, &tc.call_id) {
                    continue;
                }
                seq += 1;
                let mut tev = ParsedEvent::new(seq, "assistant", "tool_use", tc.args);
                tev.timestamp = record_ts.clone();
                tev.model = model.clone();
                tev.tool_name = Some(tc.name);
                tev.tool_call_id = tc.call_id;
                events.push(tev);
            }
            continue;
        }

        let ev_ts = record_ts;
        let ev_err = find_dsh_is_error(&nodes);
        // The message has an id of its own beside the id of the call.
        let source_id = &val["data"]["message"]["source"]["callId"];
        let result_call_id = source_id
            .as_str()
            .map(str::to_string)
            .or_else(|| find_dsh_call_id(&nodes, event_type == "tool_result"));

        let thinking = nodes
            .iter()
            .flat_map(|node| [&node["content"], &node["parts"]])
            .map(thinking_text)
            .find(|text| !text.is_empty());
        let has_thinking = thinking.is_some();
        if let Some(text) = thinking {
            seq += 1;
            let mut ev = ParsedEvent::new(seq, "assistant", "thinking", text);
            ev.timestamp = ev_ts.clone();
            ev.model = model.clone();
            events.push(ev);
        }

        if event_type == "tool_result" && !is_new(&mut seen_results, &result_call_id) {
            // A shorter copy, written when DSH makes the prompt smaller.
            if val["surfaceOp"].is_object() {
                continue;
            }
        }
        let first = events.len();
        if !content.trim().is_empty() || (tool_calls.is_empty() && !has_thinking) {
            seq += 1;
            let mut ev = ParsedEvent::new(seq, &role, &event_type, content);
            ev.timestamp = ev_ts.clone();
            ev.model = model.clone();
            ev.is_error = ev_err;
            if event_type == "tool_result" {
                if ev.content.is_empty() {
                    ev.content = content_text(&val["data"]["error"]["message"]);
                }
                ev.tool_result_for = result_call_id;
            }
            events.push(ev);
        }

        for tc in tool_calls {
            if !is_new(&mut seen_calls, &tc.call_id) {
                continue;
            }
            seq += 1;
            let mut tev = ParsedEvent::new(seq, "assistant", "tool_use", tc.args);
            tev.timestamp = ev_ts.clone();
            tev.model = model.clone();
            tev.tool_name = Some(tc.name);
            tev.tool_call_id = tc.call_id;
            events.push(tev);
        }

        if usage != (0, 0, 0, 0) {
            if events.len() == first {
                seq += 1;
                let mut ev = ParsedEvent::new(seq, "assistant", "usage", "");
                ev.timestamp = ev_ts;
                ev.model = model;
                events.push(ev);
            }
            let ev = &mut events[first];
            (
                ev.input_tokens,
                ev.output_tokens,
                ev.cache_read_tokens,
                ev.cache_write_tokens,
            ) = usage;
        }
    }

    if events.is_empty() {
        return Ok(header.is_some());
    }

    let mut session = ParsedSession::new(format!("dsh:{session_id}"), "deepseek_dsh");
    session.file_path = Some(path.to_string_lossy().to_string());
    session.title = title;
    session.cwd = cwd;
    session.parent = parent.map(|id| (format!("dsh:{id}"), kind));
    session.primary_model = primary_model;
    session.started_at = started_at;
    session.ended_at = ended_at;
    session.events = events;
    persist_parsed_session(conn, session, summary)?;
    Ok(true)
}

/// Remembers a call id. A call without one is always new.
fn is_new(seen: &mut HashSet<String>, id: &Option<String>) -> bool {
    id.as_ref().is_none_or(|id| seen.insert(id.clone()))
}

fn is_thinking(block: &Value) -> bool {
    matches!(block["type"].as_str(), Some("thinking" | "reasoning"))
        || block["thinking"].is_string()
}

/// The thinking in a list of content blocks.
fn thinking_text(content: &Value) -> String {
    let blocks = content.as_array().into_iter().flatten();
    blocks
        .filter(|block| is_thinking(block))
        .filter_map(|block| block["thinking"].as_str().or(block["text"].as_str()))
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn collect_dsh_nodes(val: &Value) -> Vec<&Value> {
    fn visit<'a>(v: &'a Value, out: &mut Vec<&'a Value>, depth: usize) {
        if depth > 5 || !v.is_object() {
            return;
        }
        out.push(v);
        for key in [
            "event", "data", "payload", "message", "record", "body", "session", "delta",
        ] {
            if let Some(child) = v.get(key) {
                if child.is_object() {
                    visit(child, out, depth + 1);
                }
            }
        }
    }
    let mut out = Vec::new();
    visit(val, &mut out, 0);
    out
}

fn normalize_dsh_token(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 4);
    let mut prev_lower = false;
    for ch in s.chars() {
        if ch.is_ascii_uppercase() {
            if prev_lower {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
            prev_lower = false;
        } else if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_lower = true;
        } else {
            if !out.ends_with('_') && !out.is_empty() {
                out.push('_');
            }
            prev_lower = false;
        }
    }
    out.trim_matches('_').to_string()
}

fn find_dsh_session_id(nodes: &[&Value]) -> Option<String> {
    for node in nodes {
        for key in [
            "sessionId",
            "session_id",
            "conversation_id",
            "conversationId",
            "chat_id",
            "chatId",
        ] {
            if let Some(v) = node.get(key) {
                if let Some(s) = v.as_str() {
                    if !s.trim().is_empty() {
                        return Some(s.to_string());
                    }
                }
                if let Some(s) = v.get("id").and_then(|x| x.as_str()) {
                    if !s.trim().is_empty() {
                        return Some(s.to_string());
                    }
                }
            }
        }
        if let Some(v) = node.get("session") {
            if let Some(s) = v.as_str() {
                if !s.trim().is_empty() {
                    return Some(s.to_string());
                }
            }
            if let Some(s) = v.get("id").and_then(|x| x.as_str()) {
                if !s.trim().is_empty() {
                    return Some(s.to_string());
                }
            }
        }
        let looks_like_session = ["kind", "type", "event_type", "eventType"]
            .iter()
            .any(|key| {
                node.get(*key)
                    .and_then(|v| v.as_str())
                    .map(|v| {
                        matches!(
                            normalize_dsh_token(v).as_str(),
                            "session"
                                | "session_meta"
                                | "session_start"
                                | "session_header"
                                | "session_info"
                                | "session_created"
                        )
                    })
                    .unwrap_or(false)
            });
        if looks_like_session {
            if let Some(s) = node.get("id").and_then(|v| v.as_str()) {
                if !s.trim().is_empty() {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

fn find_dsh_string(nodes: &[&Value], keys: &[&str]) -> Option<String> {
    for node in nodes {
        for key in keys {
            if let Some(s) = node.get(*key).and_then(|v| v.as_str()) {
                if !s.trim().is_empty() {
                    return Some(s.trim().to_string());
                }
            }
        }
    }
    None
}

fn find_dsh_model(nodes: &[&Value]) -> Option<String> {
    for node in nodes {
        for key in ["model", "model_name", "modelName"] {
            if let Some(v) = node.get(key) {
                if let Some(s) = v.as_str() {
                    if !s.trim().is_empty() {
                        return Some(s.to_string());
                    }
                }
                if let Some(s) = v
                    .get("name")
                    .or_else(|| v.get("id"))
                    .and_then(|x| x.as_str())
                {
                    if !s.trim().is_empty() {
                        return Some(s.to_string());
                    }
                }
            }
        }
    }
    None
}

fn find_dsh_timestamp(nodes: &[&Value]) -> Option<String> {
    for node in nodes {
        for key in [
            "timestamp",
            "ts",
            "created_at",
            "createdAt",
            "time",
            "at",
            "date",
            "event_time",
            "eventTime",
            "updated_at",
            "updatedAt",
        ] {
            if let Some(v) = node.get(key) {
                if let Some(ts) = value_to_timestamp(v) {
                    return Some(ts);
                }
            }
        }
    }
    None
}

fn value_to_timestamp(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Value::Number(n) => {
            let num = n.as_f64()?;
            if !num.is_finite() || num <= 0.0 {
                return None;
            }
            let dt = if num >= 1e14 {
                chrono::DateTime::<chrono::Utc>::from_timestamp_millis((num / 1000.0) as i64)
            } else if num >= 1e11 {
                chrono::DateTime::<chrono::Utc>::from_timestamp_millis(num as i64)
            } else {
                chrono::DateTime::<chrono::Utc>::from_timestamp(num as i64, 0)
            }?;
            Some(dt.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        }
        _ => None,
    }
}

fn find_dsh_content(nodes: &[&Value]) -> String {
    for node in nodes {
        for key in ["content", "text", "parts", "delta", "output", "result"] {
            if let Some(v) = node.get(key) {
                let text = extract_content(Some(v));
                if !text.trim().is_empty() {
                    return text;
                }
            }
        }
    }
    String::new()
}

fn find_dsh_usage(nodes: &[&Value]) -> (i64, i64, i64, i64) {
    for node in nodes {
        for key in [
            "usage",
            "token_usage",
            "tokenUsage",
            "tokens",
            "usage_stats",
            "usageStats",
        ] {
            if let Some(u) = node.get(key) {
                if let Some(v) = parse_dsh_usage(u) {
                    return v;
                }
            }
        }
        let has_explicit = [
            "input_tokens",
            "inputTokens",
            "prompt_tokens",
            "promptTokens",
            "output_tokens",
            "outputTokens",
            "completion_tokens",
            "completionTokens",
            "cache_read_tokens",
            "cached_tokens",
        ]
        .iter()
        .any(|k| node.get(*k).is_some());
        if has_explicit {
            if let Some(v) = parse_dsh_usage(node) {
                return v;
            }
        }
    }
    (0, 0, 0, 0)
}

fn parse_dsh_usage(u: &Value) -> Option<(i64, i64, i64, i64)> {
    if !u.is_object() {
        return None;
    }
    let input = u
        .get("input_tokens")
        .or_else(|| u.get("inputTokens"))
        .or_else(|| u.get("input"))
        .or_else(|| u.get("prompt_tokens"))
        .or_else(|| u.get("promptTokens"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let output = u
        .get("output_tokens")
        .or_else(|| u.get("outputTokens"))
        .or_else(|| u.get("output"))
        .or_else(|| u.get("completion_tokens"))
        .or_else(|| u.get("completionTokens"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let cache_read = u
        .get("cache_read_tokens")
        .or_else(|| u.get("cacheReadTokens"))
        .or_else(|| u.get("cache_read"))
        .or_else(|| u.get("cached_tokens"))
        .or_else(|| u.get("cachedTokens"))
        .or_else(|| {
            u.get("prompt_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
        })
        .or_else(|| {
            u.get("input_tokens_details")
                .and_then(|d| d.get("cached_tokens"))
        })
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let cache_write = u
        .get("cache_write_tokens")
        .or_else(|| u.get("cacheWriteTokens"))
        .or_else(|| u.get("cache_write"))
        .or_else(|| {
            u.get("cache_creation")
                .and_then(|c| c.get("ephemeral_5m_input_tokens"))
        })
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    if input == 0 && output == 0 && cache_read == 0 && cache_write == 0 {
        None
    } else {
        Some((input, output, cache_read, cache_write))
    }
}

fn collect_dsh_tool_calls(nodes: &[&Value]) -> Vec<DshToolCall> {
    let mut out = Vec::new();
    for node in nodes {
        for key in ["tool_calls", "toolCalls", "function_calls", "functionCalls"] {
            if let Some(arr) = node.get(key).and_then(|v| v.as_array()) {
                for tc in arr {
                    out.push(parse_dsh_tool_call(tc));
                }
            }
        }
        for key in ["content", "parts"] {
            if let Some(arr) = node.get(key).and_then(|v| v.as_array()) {
                for part in arr {
                    let part_type = part
                        .get("type")
                        .or_else(|| part.get("kind"))
                        .and_then(|v| v.as_str())
                        .map(normalize_dsh_token)
                        .unwrap_or_default();
                    if part_type.contains("tool_use")
                        || part_type.contains("tool_call")
                        || part_type.contains("function_call")
                    {
                        out.push(parse_dsh_tool_call(part));
                    }
                }
            }
        }
    }
    let mut unique: Vec<DshToolCall> = Vec::new();
    for tc in out {
        let dup = tc.call_id.is_some()
            && unique
                .iter()
                .any(|u| u.name == tc.name && u.args == tc.args && u.call_id == tc.call_id);
        if !dup {
            unique.push(tc);
        }
    }
    unique
}

fn parse_dsh_tool_call(tc: &Value) -> DshToolCall {
    let name = tc
        .get("name")
        .or_else(|| tc.get("tool_name"))
        .or_else(|| tc.get("toolName"))
        .or_else(|| tc.get("tool"))
        .or_else(|| tc.get("function").and_then(|f| f.get("name")))
        .and_then(|v| v.as_str())
        .unwrap_or("tool")
        .to_string();
    let args = tc
        .get("arguments")
        .or_else(|| tc.get("args"))
        .or_else(|| tc.get("input"))
        .or_else(|| tc.get("parameters"))
        .or_else(|| tc.get("function").and_then(|f| f.get("arguments")))
        .map(value_to_text)
        .unwrap_or_default();
    let call_id = tc
        .get("id")
        .or_else(|| tc.get("call_id"))
        .or_else(|| tc.get("callId"))
        .or_else(|| tc.get("tool_call_id"))
        .or_else(|| tc.get("toolCallId"))
        .or_else(|| tc.get("tool_use_id"))
        .or_else(|| tc.get("toolUseId"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    DshToolCall {
        name,
        args,
        call_id,
    }
}

fn find_dsh_tool_name(nodes: &[&Value]) -> Option<String> {
    for node in nodes {
        for key in [
            "tool_name",
            "toolName",
            "tool",
            "function_name",
            "functionName",
            "name",
        ] {
            if let Some(s) = node.get(key).and_then(|v| v.as_str()) {
                if !s.trim().is_empty() {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

fn find_dsh_tool_args(nodes: &[&Value], fallback: &str) -> String {
    for node in nodes {
        for key in [
            "arguments",
            "args",
            "input",
            "parameters",
            "tool_input",
            "toolInput",
        ] {
            if let Some(v) = node.get(key) {
                let text = value_to_text(v);
                if !text.trim().is_empty() {
                    return text;
                }
            }
        }
        if let Some(args) = node.get("function").and_then(|f| f.get("arguments")) {
            let text = value_to_text(args);
            if !text.trim().is_empty() {
                return text;
            }
        }
    }
    fallback.to_string()
}

fn find_dsh_call_id(nodes: &[&Value], allow_generic_id: bool) -> Option<String> {
    for node in nodes {
        for key in [
            "tool_call_id",
            "toolCallId",
            "call_id",
            "callId",
            "tool_use_id",
            "toolUseId",
        ] {
            if let Some(s) = node.get(key).and_then(|v| v.as_str()) {
                if !s.trim().is_empty() {
                    return Some(s.to_string());
                }
            }
        }
        if allow_generic_id {
            if let Some(s) = node.get("id").and_then(|v| v.as_str()) {
                if !s.trim().is_empty() {
                    return Some(s.to_string());
                }
            }
        }
    }
    None
}

fn find_dsh_is_error(nodes: &[&Value]) -> bool {
    for node in nodes {
        for key in ["is_error", "isError"] {
            if let Some(v) = node.get(key) {
                if let Some(b) = v.as_bool() {
                    if b {
                        return true;
                    }
                } else if let Some(i) = v.as_i64() {
                    if i != 0 {
                        return true;
                    }
                }
            }
        }
        if let Some(v) = node.get("error") {
            match v {
                Value::Bool(true) => return true,
                Value::String(s) if !s.trim().is_empty() && s != "false" && s != "null" => {
                    return true
                }
                Value::Object(_) => return true,
                _ => {}
            }
        }
        if let Some(s) = node.get("status").and_then(|v| v.as_str()) {
            let l = s.to_lowercase();
            if l.contains("error") || l == "failed" || l == "failure" {
                return true;
            }
        }
    }
    false
}

fn classify_dsh_record(nodes: &[&Value], has_tool_calls: bool) -> Option<(String, String)> {
    let mut role_values = Vec::new();
    let mut type_values = Vec::new();
    for node in nodes {
        if let Some(r) = node.get("role").and_then(|v| v.as_str()) {
            role_values.push(normalize_dsh_token(r));
        }
        for key in ["kind", "event_type", "eventType", "type"] {
            if let Some(t) = node.get(key).and_then(|v| v.as_str()) {
                type_values.push(normalize_dsh_token(t));
            }
        }
    }
    for r in &role_values {
        if r.is_empty() {
            continue;
        }
        if r.contains("user") || r == "human" {
            return Some(("user".to_string(), "message".to_string()));
        }
        if r.contains("assistant") || matches!(r.as_str(), "ai" | "model" | "bot") {
            return Some(("assistant".to_string(), "message".to_string()));
        }
        if matches!(r.as_str(), "system" | "developer") {
            return Some(("system".to_string(), "message".to_string()));
        }
        if matches!(r.as_str(), "tool_use" | "tool_call" | "function_call") {
            return Some(("assistant".to_string(), "tool_use".to_string()));
        }
        if r == "tool"
            || r == "function"
            || r == "tool_result"
            || r == "tool_output"
            || r == "function_output"
            || r.contains("tool")
        {
            return Some(("tool".to_string(), "tool_result".to_string()));
        }
    }
    for t in &type_values {
        if t.is_empty() {
            continue;
        }
        if t.contains("tool_result")
            || t.contains("tool_output")
            || t.contains("function_call_output")
            || t.contains("tool_response")
            || matches!(
                t.as_str(),
                "tool" | "function" | "function_output" | "tool_message"
            )
        {
            return Some(("tool".to_string(), "tool_result".to_string()));
        }
        if t.contains("tool_use")
            || t.contains("tool_call")
            || t.contains("function_call")
            || t.contains("tool_invocation")
        {
            return Some(("assistant".to_string(), "tool_use".to_string()));
        }
        if t.contains("user") || matches!(t.as_str(), "human" | "human_message") {
            return Some(("user".to_string(), "message".to_string()));
        }
        if t.contains("assistant")
            || t.contains("model_response")
            || t.contains("model_message")
            || t.contains("ai_message")
            || matches!(t.as_str(), "completion" | "response")
        {
            return Some(("assistant".to_string(), "message".to_string()));
        }
        if matches!(t.as_str(), "reasoning" | "thinking") {
            return Some(("assistant".to_string(), "thinking".to_string()));
        }
        if t.contains("system") || t == "developer" {
            return Some(("system".to_string(), "message".to_string()));
        }
    }
    if has_tool_calls {
        return Some(("assistant".to_string(), "message".to_string()));
    }
    for t in &type_values {
        if matches!(t.as_str(), "message" | "chat_message" | "turn" | "text") {
            return Some(("assistant".to_string(), "message".to_string()));
        }
    }
    None
}

fn read_dsh_values(path: &Path) -> Result<Vec<Value>> {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();
    let mut text = String::new();
    if name.ends_with(".zstd") || name.ends_with(".zst") {
        let file = File::open(path)?;
        let mut decoder = zstd::stream::read::Decoder::new(file)?;
        decoder.read_to_string(&mut text)?;
    } else {
        let file = File::open(path)?;
        let reader = BufReader::new(file);
        for line in reader.lines().map_while(|l| l.ok()) {
            text.push_str(&line);
            text.push('\n');
        }
    }
    let mut out = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(t) {
            out.push(v);
        }
    }
    Ok(out)
}

fn normalize_role_content(raw_role: &str, content_raw: &str) -> (String, String) {
    let l = raw_role.to_lowercase();
    let role = if l.contains("user") || l == "human" {
        "user"
    } else if l.contains("tool") || l.contains("function") {
        "tool"
    } else if l.contains("system") {
        "system"
    } else {
        "assistant"
    };
    // Try JSON content envelope first.
    if let Ok(v) = serde_json::from_str::<Value>(content_raw) {
        let text = extract_content(Some(&v));
        if !text.trim().is_empty() {
            return (role.to_string(), text);
        }
    }
    (role.to_string(), content_raw.to_string())
}

fn extract_content(content: Option<&Value>) -> String {
    let Some(c) = content else {
        return String::new();
    };
    if let Some(s) = c.as_str() {
        return s.to_string();
    }
    if let Some(arr) = c.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                if !s.is_empty() {
                    parts.push(s.to_string());
                }
            } else if is_thinking(item) {
                continue;
            } else if item["type"] == "image" {
                parts.push(content_text(item));
            } else if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                if !t.is_empty() {
                    parts.push(t.to_string());
                }
            } else if let Some(t) = item.get("content") {
                let text = extract_content(Some(t));
                if !text.is_empty() {
                    parts.push(text);
                }
            } else if let Some(t) = item.get("value").and_then(|v| v.as_str()) {
                if !t.is_empty() {
                    parts.push(t.to_string());
                }
            } else if let Some(t) = item.get("output").and_then(|v| v.as_str()) {
                if !t.is_empty() {
                    parts.push(t.to_string());
                }
            }
        }
        return parts.join("\n");
    }
    if let Some(t) = c.get("text").and_then(|v| v.as_str()) {
        return t.to_string();
    }
    if let Some(t) = c.get("content") {
        let text = extract_content(Some(t));
        if !text.is_empty() {
            return text;
        }
    }
    if let Some(t) = c.get("parts") {
        let text = extract_content(Some(t));
        if !text.is_empty() {
            return text;
        }
    }
    if let Some(t) = c.get("value").and_then(|v| v.as_str()) {
        return t.to_string();
    }
    if let Some(t) = c.get("message") {
        let text = extract_content(Some(t));
        if !text.is_empty() {
            return text;
        }
    }
    String::new()
}

fn value_to_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn get_text(row: &rusqlite::Row<'_>, cols: &[String], names: &[&str]) -> Option<String> {
    for n in names {
        if cols.iter().any(|c| c.eq_ignore_ascii_case(n)) {
            if let Ok(v) = row.get::<_, rusqlite::types::Value>(*n) {
                match v {
                    rusqlite::types::Value::Text(s) if !s.is_empty() => return Some(s),
                    rusqlite::types::Value::Integer(i) => return Some(i.to_string()),
                    rusqlite::types::Value::Real(f) => return Some(f.to_string()),
                    _ => {}
                }
            }
        }
    }
    None
}

fn get_i64(row: &rusqlite::Row<'_>, cols: &[String], names: &[&str]) -> i64 {
    for n in names {
        if cols.iter().any(|c| c.eq_ignore_ascii_case(n)) {
            if let Ok(v) = row.get::<_, i64>(*n) {
                return v;
            }
            if let Ok(Some(v)) = row.get::<_, Option<i64>>(*n) {
                return v;
            }
        }
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::{count, memory_db};

    #[test]
    fn marks_unrecognized_dsh_formats_as_errors() {
        let dir = std::env::temp_dir().join(format!(
            "palinex_dsh_unsupported_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("unknown.jsonl");
        std::fs::write(
            &path,
            r#"{"kind":"opaque_record","payload":{"blob":"value"}}"#,
        )
        .unwrap();
        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_dsh_dir(&mut conn, &dir, &mut summary).unwrap();
        assert_eq!(summary.sessions_indexed, 0);
        assert!(!summary.errors.is_empty());
        let status: String = conn
            .query_row(
                "SELECT status FROM file_index WHERE file_path = ?1",
                [path.to_string_lossy().to_string()],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, "error");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn indexes_synthetic_dsh_jsonl_and_zstd() {
        let dir = std::env::temp_dir().join(format!("palinex_dsh_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lines = [
            r#"{"session_id":"dsh-001","cwd":"/tmp/synthetic-dsh","timestamp":"2026-04-01T10:00:00Z","type":"user","content":"Run tests"}"#,
            r#"{"session_id":"dsh-001","timestamp":"2026-04-01T10:00:02Z","type":"assistant","model":"deepseek-chat","content":"Running now","usage":{"input_tokens":100,"output_tokens":25}}"#,
            r#"{"session_id":"dsh-001","timestamp":"2026-04-01T10:00:03Z","type":"assistant","model":"deepseek-chat","tool_calls":[{"id":"dsh-call-1","name":"shell","arguments":{"cmd":"cargo test"}}]}"#,
            r#"{"session_id":"dsh-001","timestamp":"2026-04-01T10:00:04Z","type":"tool","tool_call_id":"dsh-call-1","is_error":true,"content":"failed"}"#,
            r#"{"session_id":"dsh-001","timestamp":"2026-04-01T10:00:05Z","type":"user","content":"No, that's wrong, revert"}"#,
        ];
        let plain = dir.join("session.jsonl");
        std::fs::write(&plain, lines.join("\n")).unwrap();

        // Compressed variant with distinct session.
        let zlines = [
            r#"{"session_id":"dsh-002","timestamp":"2026-04-02T10:00:00Z","type":"user","content":"Hello zstd"}"#,
            r#"{"session_id":"dsh-002","timestamp":"2026-04-02T10:00:01Z","type":"assistant","model":"deepseek-chat","content":"Hi","usage":{"input_tokens":50,"output_tokens":10}}"#,
        ]
        .join("\n");
        let zpath = dir.join("session2.jsonl.zstd");
        let zfile = File::create(&zpath).unwrap();
        let mut enc = zstd::stream::write::Encoder::new(zfile, 3).unwrap();
        std::io::Write::write_all(&mut enc, zlines.as_bytes()).unwrap();
        enc.finish().unwrap();

        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_dsh_dir(&mut conn, &dir, &mut summary).unwrap();

        assert_eq!(summary.sessions_indexed, 2);
        assert_eq!(count(&conn, "sessions"), 2);
        assert_eq!(count(&conn, "events"), 7);
        assert_eq!(count(&conn, "events_fts"), 7);
        assert_eq!(count(&conn, "tool_calls"), 1);
        assert_eq!(count(&conn, "model_usage"), 2);

        let (corrections, errors): (i64, i64) = conn
            .query_row(
                "SELECT correction_signals, error_signals FROM sessions WHERE id = 'dsh:dsh-001'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(corrections, 1);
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
}
