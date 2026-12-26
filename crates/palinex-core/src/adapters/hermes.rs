use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use walkdir::WalkDir;

use super::{
    content_text, fingerprint_changed, mark_file_indexed, mark_fingerprint_indexed,
    open_external_sqlite_readonly, persist_parsed_session, sql_i64, sql_text, sqlite_fingerprint,
    table_columns, table_exists, ParsedEvent, ParsedSession, ScanSummary,
};

pub fn index_hermes_dir(
    conn: &mut Connection,
    root: &Path,
    summary: &mut ScanSummary,
) -> Result<()> {
    if root.is_file() {
        if is_sqlite_path(root) {
            return index_hermes_sqlite(conn, root, summary);
        }
        return index_hermes_jsonl(conn, root, summary);
    }
    if !root.exists() {
        return Ok(());
    }
    for name in ["state.db", "hermes.db", "state.sqlite"] {
        let p = root.join(name);
        if p.is_file() {
            if let Err(e) = index_hermes_sqlite(conn, &p, summary) {
                summary.errors.push(format!("{}: {}", p.display(), e));
            }
            break;
        }
    }
    let jsonl_root = if root.join("sessions").is_dir() {
        root.join("sessions")
    } else {
        root.to_path_buf()
    };
    for entry in WalkDir::new(&jsonl_root)
        .max_depth(3)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
            continue;
        }
        if let Err(e) = index_hermes_jsonl(conn, path, summary) {
            summary.errors.push(format!("{}: {}", path.display(), e));
        }
    }
    Ok(())
}

fn is_sqlite_path(path: &Path) -> bool {
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    ext == "db" || ext == "sqlite" || ext == "sqlite3"
}

fn index_hermes_sqlite(
    conn: &mut Connection,
    path: &Path,
    summary: &mut ScanSummary,
) -> Result<()> {
    let key = path.to_string_lossy().to_string();
    let (size, mtime) = sqlite_fingerprint(path);
    if !fingerprint_changed(conn, &key, size, mtime)? {
        summary.files_skipped += 1;
        return Ok(());
    }
    let ext = open_external_sqlite_readonly(path)?;
    let mut metas: BTreeMap<String, ParsedSession> = BTreeMap::new();
    // Hermes counts tokens for the whole session, not for each reply.
    let mut totals: BTreeMap<String, [i64; 4]> = BTreeMap::new();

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
        while let Some(row) = rows.next()? {
            let Some(id) = sql_text(row, &["id", "session_id"]) else {
                continue;
            };
            let mut s = ParsedSession::new(format!("hermes:{id}"), "hermes");
            s.file_path = Some(key.clone());
            s.title = sql_text(row, &["title", "name", "summary"]);
            s.cwd = sql_text(row, &["cwd", "directory", "workspace", "project_path"]);
            s.primary_model = sql_text(row, &["model", "model_name"]);
            s.started_at = normalize_timestamp(sql_text(
                row,
                &["created_at", "createdAt", "started_at", "time_created"],
            ));
            s.ended_at =
                normalize_timestamp(sql_text(row, &["updated_at", "updatedAt", "ended_at"]));
            s.parent = sql_text(row, &["parent_session_id"])
                .map(|parent| (format!("hermes:{parent}"), "subagent"));
            totals.insert(
                id.clone(),
                [
                    sql_i64(row, &["input_tokens"]),
                    sql_i64(row, &["output_tokens"]),
                    sql_i64(row, &["cache_read_tokens"]),
                    sql_i64(row, &["cache_write_tokens"]),
                ],
            );
            metas.insert(id, s);
        }
        break;
    }

    let mut tables: Vec<String> = Vec::new();
    for preferred in ["messages", "message", "turns", "events"] {
        if table_exists(&ext, preferred)? {
            tables.push(preferred.to_string());
        }
    }
    if tables.is_empty() {
        tables = super::list_user_tables(&ext)?;
    }

    let mut seq_by_session: BTreeMap<String, i64> = BTreeMap::new();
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
        while let Some(row) = rows.next()? {
            let sid = sql_text(
                row,
                &["session_id", "sessionId", "conversation_id", "session"],
            )
            .unwrap_or_else(|| "default".to_string());
            let role_raw = sql_text(row, &["role", "type", "kind"]).unwrap_or_default();
            let content_raw =
                sql_text(row, &["content", "text", "message", "body", "data"]).unwrap_or_default();
            let tool_name = sql_text(row, &["tool_name", "tool", "name"]);
            let role_l = role_raw.to_lowercase();
            let (role, event_type) = if role_l.contains("tool") || role_l.contains("function") {
                ("tool", "tool_result")
            } else if tool_name.is_some() {
                ("assistant", "tool_use")
            } else if role_l.contains("user") || role_l.contains("human") {
                ("user", "message")
            } else if role_l.contains("system") {
                ("system", "message")
            } else {
                ("assistant", "message")
            };

            let seq = seq_by_session.entry(sid.clone()).or_insert(0);
            let thinking = sql_text(row, &["reasoning", "reasoning_content"])
                .filter(|t| role == "assistant" && !t.trim().is_empty());
            let calls = sql_text(row, &["tool_calls"])
                .and_then(|calls| serde_json::from_str::<Vec<Value>>(&calls).ok())
                .unwrap_or_default();
            // A reply that only thinks or calls tools has no text.
            let blank = content_raw.trim().is_empty()
                && event_type == "message"
                && (thinking.is_some() || !calls.is_empty());
            *seq += 1;

            let mut ev = ParsedEvent::new(*seq, role, event_type, content_raw);
            ev.timestamp = normalize_timestamp(sql_text(
                row,
                &["timestamp", "created_at", "time", "createdAt"],
            ));
            ev.model = sql_text(row, &["model", "model_name"]);
            ev.tool_name = tool_name;
            let call_id = sql_text(row, &["tool_call_id", "call_id", "callId", "toolCallId"]);
            if event_type == "tool_use" {
                ev.tool_call_id = call_id;
            } else if event_type == "tool_result" {
                ev.tool_result_for = call_id;
            }
            ev.is_error = sql_text(row, &["status", "error"])
                .map(|s| {
                    let l = s.to_lowercase();
                    l.contains("error") || l == "failed" || l == "1" || l == "true"
                })
                .unwrap_or(false)
                || sql_i64(row, &["is_error", "isError"]) != 0;
            ev.input_tokens = sql_i64(row, &["input_tokens", "inputTokens", "prompt_tokens"]);
            ev.output_tokens =
                sql_i64(row, &["output_tokens", "outputTokens", "completion_tokens"]);
            ev.cache_read_tokens = sql_i64(row, &["cache_read_tokens", "cached_tokens"]);
            if blank {
                ev.event_type = "usage".to_string();
            }

            let entry = metas.entry(sid.clone()).or_insert_with(|| {
                let mut s = ParsedSession::new(format!("hermes:{sid}"), "hermes");
                s.file_path = Some(key.clone());
                s
            });
            let mut extra = Vec::new();
            if let Some(text) = thinking {
                extra.push(ParsedEvent::new(0, "assistant", "thinking", text));
            }
            extra.extend(calls.iter().map(|call| tool_call(0, call)));
            for e in &mut extra {
                e.timestamp = ev.timestamp.clone();
                e.model = ev.model.clone();
            }
            let calls = extra.split_off(usize::from(
                extra.first().is_some_and(|e| e.event_type == "thinking"),
            ));
            let own = (!blank || ev.has_tokens()).then_some(ev);
            *seq -= 1;
            for mut e in extra.into_iter().chain(own).chain(calls) {
                *seq += 1;
                e.seq = *seq;
                entry.events.push(e);
            }
        }
    }

    for (id, mut s) in metas {
        if s.events.is_empty() {
            continue;
        }
        let total = totals.get(&id).copied().unwrap_or_default();
        if total != [0; 4] && !s.events.iter().any(ParsedEvent::has_tokens) {
            let last = s.events.last();
            let mut usage = ParsedEvent::new(0, "assistant", "usage", "");
            usage.timestamp = last.and_then(|e| e.timestamp.clone());
            usage.seq = last.map_or(0, |e| e.seq) + 1;
            usage.model = s.primary_model.clone();
            [
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_tokens,
                usage.cache_write_tokens,
            ] = total;
            s.events.push(usage);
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
    mark_fingerprint_indexed(conn, &key, "hermes", size, mtime)?;
    summary.files_scanned += 1;
    Ok(())
}

fn index_hermes_jsonl(conn: &mut Connection, path: &Path, summary: &mut ScanSummary) -> Result<()> {
    let (needs, size, mtime) = super::file_needs_indexing(conn, path)?;
    if !needs {
        summary.files_skipped += 1;
        return Ok(());
    }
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
        mark_file_indexed(conn, path, "hermes", size, mtime)?;
        return Ok(());
    }

    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let mut session_id = stem;
    let mut title: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut started_at: Option<String> = None;
    let mut ended_at: Option<String> = None;
    let mut primary_model: Option<String> = None;
    let mut events: Vec<ParsedEvent> = Vec::new();
    let mut seq = 0i64;

    for val in &values {
        if let Some(sid) = val
            .get("session_id")
            .or_else(|| val.get("sessionId"))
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
        if let Some(t) = normalize_timestamp(
            val.get("timestamp")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
        ) {
            if started_at.is_none() {
                started_at = Some(t.clone());
            }
            ended_at = Some(t);
        }
        let msg = val.get("message").unwrap_or(val);
        let raw_role = msg
            .get("role")
            .or_else(|| val.get("role"))
            .or_else(|| val.get("type"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let role = match raw_role.to_lowercase().as_str() {
            "user" | "human" => "user",
            "tool" | "tool_result" | "toolresult" => "tool",
            "system" => "system",
            "assistant" | "ai" | "model" => "assistant",
            _ => {
                if msg.get("tool_calls").is_some() {
                    "assistant"
                } else {
                    continue;
                }
            }
        };
        let content = content_text(msg.get("content").unwrap_or(&val["content"]));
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
        let model = msg
            .get("model")
            .or_else(|| val.get("model"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string());
        if primary_model.is_none() {
            primary_model = model.clone();
        }
        let usage = msg
            .get("usage")
            .or_else(|| val.get("usage"))
            .or_else(|| val.get("tokens"));
        let in_tok = usage
            .and_then(|u| u.get("input_tokens").or_else(|| u.get("input")))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let out_tok = usage
            .and_then(|u| u.get("output_tokens").or_else(|| u.get("output")))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let cache_r = usage
            .and_then(|u| u.get("cache_read_tokens").or_else(|| u.get("cache_read")))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);

        let thinking = msg["reasoning"]
            .as_str()
            .or(msg["reasoning_content"].as_str())
            .filter(|t| role == "assistant" && !t.trim().is_empty());
        if let Some(text) = thinking {
            seq += 1;
            let mut ev = ParsedEvent::new(seq, "assistant", "thinking", text);
            ev.timestamp = normalize_timestamp(val["timestamp"].as_str().map(str::to_string));
            ev.model = model.clone();
            events.push(ev);
        }

        seq += 1;
        let mut ev = ParsedEvent::new(
            seq,
            role,
            if role == "tool" {
                "tool_result"
            } else {
                "message"
            },
            content,
        );
        ev.timestamp = normalize_timestamp(
            val.get("timestamp")
                .or_else(|| msg.get("timestamp"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string()),
        );
        ev.model = model;
        ev.tool_name = msg
            .get("tool_name")
            .or_else(|| msg.get("name"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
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
        if role == "tool" {
            ev.tool_result_for = result_call_id;
        }
        ev.is_error = msg
            .get("is_error")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        ev.input_tokens = in_tok;
        ev.output_tokens = out_tok;
        ev.cache_read_tokens = cache_r;
        let ev_ts = ev.timestamp.clone();
        let ev_model = ev.model.clone();
        events.push(ev);

        if let Some(calls) = msg.get("tool_calls").and_then(|v| v.as_array()) {
            for tc in calls {
                seq += 1;
                let mut tev = tool_call(seq, tc);
                tev.timestamp = ev_ts.clone();
                tev.model = ev_model.clone();
                events.push(tev);
            }
        }
    }

    if !events.is_empty() {
        let mut session = ParsedSession::new(format!("hermes:{session_id}"), "hermes");
        session.file_path = Some(path.to_string_lossy().to_string());
        session.title = title;
        session.cwd = cwd;
        session.primary_model = primary_model;
        session.started_at = started_at;
        session.ended_at = ended_at;
        session.events = events;
        persist_parsed_session(conn, session, summary)?;
    }
    mark_file_indexed(conn, path, "hermes", size, mtime)?;
    summary.files_scanned += 1;
    Ok(())
}

fn normalize_timestamp(raw: Option<String>) -> Option<String> {
    let raw = raw?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(value) = trimmed.parse::<f64>() {
        let ms = if value > 1.0e11 {
            value as i64
        } else {
            (value * 1000.0) as i64
        };
        if let Some(dt) = DateTime::<Utc>::from_timestamp_millis(ms) {
            return Some(dt.to_rfc3339());
        }
    }
    Some(trimmed.to_string())
}

fn tool_call(seq: i64, call: &Value) -> ParsedEvent {
    let function = &call["function"];
    let args = [&call["arguments"], &call["args"], &function["arguments"]]
        .into_iter()
        .find(|v| !v.is_null())
        .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_string))
        .unwrap_or_default();
    let mut ev = ParsedEvent::new(seq, "assistant", "tool_use", args);
    let name = call["name"].as_str().or(function["name"].as_str());
    ev.tool_name = Some(name.unwrap_or("tool").to_string());
    ev.tool_call_id = ["id", "call_id", "callId"]
        .iter()
        .find_map(|key| call[*key].as_str().filter(|s| !s.is_empty()))
        .map(str::to_string);
    ev
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::{count, memory_db};

    #[test]
    fn normalizes_epoch_seconds_timestamps() {
        let iso = normalize_timestamp(Some("1780570734.7606187".to_string())).unwrap();
        assert!(iso.starts_with("2026-06-04"), "got {iso}");
        assert!(iso.contains('T'));
        let iso_ms = normalize_timestamp(Some("1780570734760".to_string())).unwrap();
        assert!(iso_ms.starts_with("2026-06-04"));
        assert_eq!(normalize_timestamp(None), None);
    }

    #[test]
    fn indexes_synthetic_hermes_state_db() {
        let dir = std::env::temp_dir().join(format!("palinex_hermes_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("state.db");
        {
            let db = Connection::open(&db_path).unwrap();
            db.execute_batch(
                "CREATE TABLE sessions (id TEXT PRIMARY KEY, title TEXT, created_at TEXT, model TEXT, cwd TEXT);
                 CREATE TABLE messages (id INTEGER PRIMARY KEY AUTOINCREMENT, session_id TEXT, role TEXT, content TEXT, tool_name TEXT, tool_call_id TEXT, is_error INTEGER, input_tokens INTEGER, output_tokens INTEGER, timestamp TEXT);",
            )
            .unwrap();
            db.execute(
                "INSERT INTO sessions VALUES ('h-1','Test hermes','2026-06-01T10:00:00Z','hermes-3','/tmp/synthetic-hermes')",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO messages (session_id, role, content, timestamp) VALUES ('h-1','user','Fix the parser','2026-06-01T10:00:01Z')",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO messages (session_id, role, content, tool_name, tool_call_id, is_error, input_tokens, output_tokens, timestamp) VALUES ('h-1','assistant','Running tests','shell','hcall-1',0,150,30,'2026-06-01T10:00:02Z')",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO messages (session_id, role, content, tool_name, tool_call_id, is_error, timestamp) VALUES ('h-1','tool','failed','shell','hcall-1',1,'2026-06-01T10:00:03Z')",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO messages (session_id, role, content, timestamp) VALUES ('h-1','user','No, that''s wrong, revert','2026-06-01T10:00:04Z')",
                [],
            )
            .unwrap();
        }

        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_hermes_dir(&mut conn, &dir, &mut summary).unwrap();

        assert!(summary.errors.is_empty(), "errors: {:?}", summary.errors);
        assert_eq!(summary.sessions_indexed, 1);
        assert_eq!(count(&conn, "sessions"), 1);
        assert_eq!(count(&conn, "events"), 4);
        assert_eq!(count(&conn, "events_fts"), 4);
        assert_eq!(count(&conn, "tool_calls"), 1);
        assert_eq!(count(&conn, "model_usage"), 1);

        let (corr, err, tokens): (i64, i64, i64) = conn
            .query_row(
                "SELECT correction_signals, error_signals, input_tokens FROM sessions WHERE id = 'hermes:h-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(corr, 1);
        assert_eq!(err, 1);
        assert_eq!(tokens, 150);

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
