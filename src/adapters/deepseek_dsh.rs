use anyhow::Result;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use walkdir::WalkDir;

use super::{
    file_needs_indexing, fingerprint_changed, mark_file_indexed, mark_fingerprint_indexed,
    mark_fingerprint_status, open_external_sqlite_readonly, persist_parsed_session,
    sqlite_fingerprint, table_columns, table_exists, ParsedEvent, ParsedSession, ScanSummary,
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
            summary.errors.push(format!("{}: {}", path.display(), e));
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
        Ok(0) if size > 0 => {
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
            *seq += 1;
            let ev_seq = *seq;
            let role_raw = get_text(row, &col_names, &["role", "type", "kind"]).unwrap_or_default();
            let content_raw = get_text(
                row,
                &col_names,
                &["content", "text", "message", "body", "data"],
            )
            .unwrap_or_default();
            let (role, text) = normalize_role_content(&role_raw, &content_raw);
            let mut ev = ParsedEvent::new(
                ev_seq,
                &role,
                if role == "tool" {
                    "tool_result"
                } else {
                    "message"
                },
                text.chars().take(16_000).collect::<String>(),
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

fn index_dsh_jsonl_file(
    conn: &mut Connection,
    path: &Path,
    summary: &mut ScanSummary,
) -> Result<usize> {
    let values = read_dsh_values(path)?;
    if values.is_empty() {
        return Ok(0);
    }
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

    for val in &values {
        if let Some(sid) = val
            .get("sessionId")
            .or_else(|| val.get("session_id"))
            .and_then(|v| v.as_str())
        {
            if !sid.trim().is_empty() {
                session_id = sid.to_string();
            }
        }
        if cwd.is_none() {
            cwd = val
                .get("cwd")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
        }
        if let Some(ts) = val.get("timestamp").and_then(|v| v.as_str()) {
            if started_at.is_none() {
                started_at = Some(ts.to_string());
            }
            ended_at = Some(ts.to_string());
        }
        if let Some(t) = val.get("title").and_then(|v| v.as_str()) {
            if title.is_none() && !t.trim().is_empty() {
                title = Some(t.chars().take(120).collect());
            }
        }

        let msg = val.get("message").unwrap_or(val);
        let raw_type = msg
            .get("role")
            .or_else(|| val.get("type"))
            .or_else(|| msg.get("type"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let (role, event_type) = match raw_type {
            "user" | "human" => ("user", "message"),
            "assistant" | "ai" | "model" => ("assistant", "message"),
            "tool" | "tool_result" | "toolResult" => ("tool", "tool_result"),
            "system" => ("system", "message"),
            _ => {
                if msg.get("tool_calls").is_some() || msg.get("toolCalls").is_some() {
                    ("assistant", "message")
                } else {
                    continue;
                }
            }
        };

        let model = msg
            .get("model")
            .or_else(|| val.get("model"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string());
        if primary_model.is_none() {
            primary_model = model.clone();
        }

        let content = extract_content(msg.get("content").or_else(|| val.get("content")));
        let usage = msg
            .get("usage")
            .or_else(|| val.get("usage"))
            .or_else(|| val.get("tokens"));
        let in_tok = usage
            .and_then(|u| {
                u.get("input_tokens")
                    .or_else(|| u.get("input"))
                    .or_else(|| u.get("prompt_tokens"))
            })
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let out_tok = usage
            .and_then(|u| {
                u.get("output_tokens")
                    .or_else(|| u.get("output"))
                    .or_else(|| u.get("completion_tokens"))
            })
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let cache_r = usage
            .and_then(|u| {
                u.get("cache_read_tokens")
                    .or_else(|| u.get("cached_tokens"))
                    .or_else(|| u.get("cache_read"))
            })
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let cache_w = usage
            .and_then(|u| u.get("cache_write_tokens").or_else(|| u.get("cache_write")))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);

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

        let ev_ts = val
            .get("timestamp")
            .or_else(|| msg.get("timestamp"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        let ev_err = msg
            .get("is_error")
            .or_else(|| val.get("is_error"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        // Tool calls embedded in message.
        let tool_calls = msg
            .get("tool_calls")
            .or_else(|| msg.get("toolCalls"))
            .or_else(|| val.get("tool_calls"))
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let result_call_id = msg
            .get("tool_call_id")
            .or_else(|| msg.get("toolCallId"))
            .or_else(|| val.get("tool_call_id"))
            .or_else(|| val.get("toolCallId"))
            .or_else(|| msg.get("call_id"))
            .or_else(|| val.get("call_id"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(|s| s.to_string());

        if !content.trim().is_empty() || tool_calls.is_empty() {
            seq += 1;
            let mut ev = ParsedEvent::new(
                seq,
                role,
                event_type,
                content.chars().take(16_000).collect::<String>(),
            );
            ev.timestamp = ev_ts.clone();
            ev.model = model.clone();
            ev.input_tokens = in_tok;
            ev.output_tokens = out_tok;
            ev.cache_read_tokens = cache_r;
            ev.cache_write_tokens = cache_w;
            ev.is_error = ev_err;
            if event_type == "tool_result" {
                ev.tool_result_for = result_call_id.clone();
            }
            events.push(ev);
        }

        for tc in tool_calls {
            let name = tc
                .get("name")
                .or_else(|| tc.get("function").and_then(|f| f.get("name")))
                .and_then(|v| v.as_str())
                .unwrap_or("tool")
                .to_string();
            let args = tc
                .get("arguments")
                .or_else(|| tc.get("args"))
                .or_else(|| tc.get("function").and_then(|f| f.get("arguments")))
                .map(value_to_text)
                .unwrap_or_default();
            let call_id = tc
                .get("id")
                .or_else(|| tc.get("call_id"))
                .or_else(|| tc.get("callId"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string());
            seq += 1;
            let mut tev = ParsedEvent::new(
                seq,
                "assistant",
                "tool_use",
                args.chars().take(4_000).collect::<String>(),
            );
            tev.timestamp = ev_ts.clone();
            tev.model = model.clone();
            tev.tool_name = Some(name);
            tev.tool_call_id = call_id;
            events.push(tev);
        }
    }

    if events.is_empty() {
        return Ok(0);
    }
    let event_count = events.len();

    let mut session = ParsedSession::new(format!("dsh:{session_id}"), "deepseek_dsh");
    session.file_path = Some(path.to_string_lossy().to_string());
    session.title = title;
    session.cwd = cwd;
    session.primary_model = primary_model;
    session.started_at = started_at;
    session.ended_at = ended_at;
    session.events = events;
    persist_parsed_session(conn, session, summary)?;
    Ok(event_count)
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
                parts.push(s.to_string());
            } else if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                parts.push(t.to_string());
            } else if let Some(t) = item.get("content").and_then(|v| v.as_str()) {
                parts.push(t.to_string());
            }
        }
        return parts.join("\n");
    }
    if let Some(t) = c.get("text").and_then(|v| v.as_str()) {
        return t.to_string();
    }
    if let Some(t) = c.get("content").and_then(|v| v.as_str()) {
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
