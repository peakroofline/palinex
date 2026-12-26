use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use super::{
    content_text, fingerprint_changed, mark_fingerprint_indexed, normalize_model_name,
    open_external_sqlite_readonly, persist_parsed_session, session_key, sql_text,
    sqlite_fingerprint, table_columns, table_exists, ParsedEvent, ParsedSession, ScanSummary,
};

pub fn index_opencode_dir(
    conn: &mut Connection,
    root: &Path,
    summary: &mut ScanSummary,
) -> Result<()> {
    let Some(db_path) = resolve_db_path(root) else {
        return Ok(());
    };
    let key = db_path.to_string_lossy().to_string();
    let (size, mtime) = sqlite_fingerprint(&db_path);
    if !fingerprint_changed(conn, &key, size, mtime)? {
        summary.files_skipped += 1;
        return Ok(());
    }

    let ext = open_external_sqlite_readonly(&db_path)?;
    let mut sessions: BTreeMap<String, ParsedSession> = BTreeMap::new();

    // Session metadata from either schema.
    for table in ["session_v2", "session"] {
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
            let mut s = ParsedSession::new(format!("opencode:{id}"), "opencode");
            s.file_path = Some(key.clone());
            s.title = sql_text(row, &["title", "name"]);
            s.cwd = sql_text(row, &["directory", "cwd", "path", "project_path"]);
            s.primary_model = sql_text(row, &["model", "model_id", "modelID"]);
            s.started_at = sql_text(
                row,
                &["time_created", "timeCreated", "created_at", "createdAt"],
            )
            .map(|s| maybe_ms_to_iso(&s));
            s.ended_at = sql_text(
                row,
                &["time_updated", "timeUpdated", "updated_at", "updatedAt"],
            )
            .map(|s| maybe_ms_to_iso(&s));
            s.parent = [("fork_session_id", "fork"), ("parent_id", "subagent")]
                .iter()
                .find_map(|(col, kind)| {
                    let parent = sql_text(row, &[col])?;
                    Some((format!("opencode:{parent}"), *kind))
                });
            sessions.insert(id, s);
        }
    }

    // One database has every session. Read only those that changed.
    let Some(versions) = session_versions(&ext)? else {
        read_messages(&ext, &key, None, &mut sessions)?;
        for s in sessions.into_values() {
            save_session(conn, s, summary)?;
        }
        mark_fingerprint_indexed(conn, &key, "opencode", size, mtime)?;
        summary.files_scanned += 1;
        return Ok(());
    };
    for (id, (count, updated)) in versions {
        let session = session_key(&key, &id);
        if !fingerprint_changed(conn, &session, count, updated)? {
            continue;
        }
        let mut one: BTreeMap<String, ParsedSession> =
            sessions.remove_entry(&id).into_iter().collect();
        read_messages(&ext, &key, Some(&id), &mut one)?;
        for s in one.into_values() {
            save_session(conn, s, summary)?;
        }
        mark_fingerprint_indexed(conn, &session, "opencode", count, updated)?;
    }
    mark_fingerprint_indexed(conn, &key, "opencode", size, mtime)?;
    summary.files_scanned += 1;
    Ok(())
}

/// Number of records and latest change of each session. `None` when the
/// database is from a version that does not keep these.
fn session_versions(ext: &Connection) -> Result<Option<BTreeMap<String, (i64, i64)>>> {
    let messages = match table_exists(ext, "session_message")? {
        true => "session_message",
        false => "message",
    };
    let mut versions: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    for (table, id) in [
        (messages, "session_id"),
        ("session_part", "session_id"),
        ("part", "session_id"),
        ("session_v2", "id"),
        ("session", "id"),
    ] {
        if !table_exists(ext, table)? {
            if table == messages {
                return Ok(None);
            }
            continue;
        }
        let cols = table_columns(ext, table)?;
        if ![id, "time_updated"]
            .iter()
            .all(|c| cols.iter().any(|x| x == c))
        {
            return Ok(None);
        }
        let mut stmt = ext.prepare(&format!(
            "SELECT \"{id}\", COUNT(*), CAST(COALESCE(MAX(time_updated), 0) AS INTEGER)
             FROM \"{table}\" WHERE \"{id}\" IS NOT NULL GROUP BY 1"
        ))?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let version = versions.entry(row.get(0)?).or_default();
            version.0 += row.get::<_, i64>(1)?;
            version.1 = version.1.max(row.get(2)?);
        }
    }
    Ok(Some(versions))
}

/// Read the messages of one session, or of all.
fn read_messages(
    ext: &Connection,
    key: &str,
    only: Option<&str>,
    sessions: &mut BTreeMap<String, ParsedSession>,
) -> Result<()> {
    if table_exists(ext, "session_message")? {
        parse_v2(ext, key, only, sessions)?;
    } else if table_exists(ext, "message")? {
        parse_v1(ext, key, only, sessions)?;
    } else if table_exists(ext, "session_part")? || table_exists(ext, "part")? {
        // v2 without session_message: still attempt parts.
        parse_v2(ext, key, only, sessions)?;
    }

    Ok(())
}

/// Limits a query to one session.
fn session_filter(only: Option<&str>) -> &'static str {
    match only {
        Some(_) => "WHERE session_id = ?1",
        None => "",
    }
}

fn save_session(
    conn: &mut Connection,
    mut s: ParsedSession,
    summary: &mut ScanSummary,
) -> Result<()> {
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
    persist_parsed_session(conn, s, summary)
}

fn resolve_db_path(root: &Path) -> Option<PathBuf> {
    if root.is_file() {
        return Some(root.to_path_buf());
    }
    for name in ["opencode.db", "opencode.sqlite", "opencode.sqlite3"] {
        let p = root.join(name);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn part_query_plan(ext: &Connection) -> Result<(Vec<String>, Vec<String>)> {
    let mut link_tables = Vec::new();
    let mut session_tables = Vec::new();
    for part_table in ["session_part", "part"] {
        if !table_exists(ext, part_table)? {
            continue;
        }
        let pcols = table_columns(ext, part_table)?;
        if let Some(col) = [
            "message_id",
            "session_message_id",
            "sessionMessageId",
            "messageId",
            "message",
        ]
        .iter()
        .find(|c| pcols.iter().any(|x| x == *c))
        {
            link_tables.push(format!(
                "SELECT * FROM \"{}\" WHERE \"{}\" = ?1 ORDER BY rowid ASC",
                part_table, col
            ));
        } else if let Some(col) = ["session_id", "sessionId"]
            .iter()
            .find(|c| pcols.iter().any(|x| x == *c))
        {
            session_tables.push(format!(
                "SELECT * FROM \"{}\" WHERE \"{}\" = ?1 ORDER BY rowid ASC",
                part_table, col
            ));
        }
    }
    Ok((link_tables, session_tables))
}

fn parse_v1(
    ext: &Connection,
    key: &str,
    only: Option<&str>,
    sessions: &mut BTreeMap<String, ParsedSession>,
) -> Result<()> {
    let msg_cols = table_columns(ext, "message")?;
    let order_col = if msg_cols.iter().any(|c| c == "time_created") {
        "time_created ASC, rowid ASC"
    } else {
        "rowid ASC"
    };
    let (link_queries, session_queries) = part_query_plan(ext)?;
    let mut link_stmts = Vec::new();
    for sql in &link_queries {
        link_stmts.push(ext.prepare(sql)?);
    }
    let mut session_stmts = Vec::new();
    for sql in &session_queries {
        session_stmts.push(ext.prepare(sql)?);
    }
    let mut session_parts_done: BTreeSet<String> = BTreeSet::new();

    let mut stmt = ext.prepare(&format!(
        "SELECT * FROM message {} ORDER BY {}",
        session_filter(only),
        order_col
    ))?;
    let mut rows = stmt.query(rusqlite::params_from_iter(only))?;
    let mut seq_by_session: BTreeMap<String, i64> = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let sid = sql_text(row, &["session_id", "sessionId", "session"])
            .unwrap_or_else(|| "default".to_string());
        let mid = sql_text(row, &["id"]).unwrap_or_default();
        let data = row_json_or_value(row, &["role", "modelID", "model", "content", "text"]);
        let role = data
            .get("role")
            .and_then(|v| v.as_str())
            .unwrap_or("assistant")
            .to_string();
        let model = extract_model(&data).or_else(|| sql_text(row, &["model"]));
        let ts = sql_text(
            row,
            &["time_created", "timeCreated", "created_at", "timestamp"],
        )
        .map(|s| maybe_ms_to_iso(&s));
        let mut usage = MessageUsage::read(&data, &role);

        // Stream parts per message instead of loading the full part table into RAM.
        let mut parts: Vec<Value> = Vec::new();
        for pstmt in link_stmts.iter_mut() {
            let mut prows = pstmt.query(params![mid])?;
            while let Some(prow) = prows.next()? {
                let part = row_json_or_value(
                    prow,
                    &["id", "type", "text", "tool", "state", "content", "error"],
                );
                parts.push(part);
            }
        }
        if link_stmts.is_empty() && session_parts_done.insert(sid.clone()) {
            for pstmt in session_stmts.iter_mut() {
                let mut prows = pstmt.query(params![sid])?;
                while let Some(prow) = prows.next()? {
                    let part = row_json_or_value(
                        prow,
                        &["id", "type", "text", "tool", "state", "content", "error"],
                    );
                    parts.push(part);
                }
            }
        }

        let entry = sessions.entry(sid.clone()).or_insert_with(|| {
            let mut s = ParsedSession::new(format!("opencode:{sid}"), "opencode");
            s.file_path = Some(key.to_string());
            s
        });
        let seq = seq_by_session.entry(sid).or_insert(0);
        let mut emitted = false;

        for part in &parts {
            let before = entry.events.len();
            append_part_events(
                &mut entry.events,
                seq,
                part,
                &role,
                model.clone(),
                ts.clone(),
                &mut usage,
                &mut emitted,
            );
            if entry.events.len() == before && !part_has_meaning(part) {
                continue;
            }
        }
        if !emitted {
            let content = extract_content(data.get("content").or_else(|| data.get("text")));
            *seq += 1;
            let mut ev = ParsedEvent::new(
                *seq,
                &role,
                if role == "tool" {
                    "tool_result"
                } else {
                    "message"
                },
                content,
            );
            ev.timestamp = ts;
            ev.model = model;
            usage.move_to(&mut ev);
            entry.events.push(ev);
        }
    }
    Ok(())
}

fn parse_v2(
    ext: &Connection,
    key: &str,
    only: Option<&str>,
    sessions: &mut BTreeMap<String, ParsedSession>,
) -> Result<()> {
    let mut seq_by_session: BTreeMap<String, i64> = BTreeMap::new();
    let (link_queries, session_queries) = part_query_plan(ext)?;
    let mut link_stmts = Vec::new();
    for sql in &link_queries {
        link_stmts.push(ext.prepare(sql)?);
    }
    let mut session_stmts = Vec::new();
    for sql in &session_queries {
        session_stmts.push(ext.prepare(sql)?);
    }
    let mut session_parts_done: BTreeSet<String> = BTreeSet::new();

    if table_exists(ext, "session_message")? {
        let cols = table_columns(ext, "session_message")?;
        let order = if cols.iter().any(|c| c == "seq") {
            "seq ASC, rowid ASC"
        } else if cols.iter().any(|c| c == "time_created") {
            "time_created ASC, rowid ASC"
        } else {
            "rowid ASC"
        };
        let copies = ForkCopies::read(ext)?;
        let mut stmt = ext.prepare(&format!(
            "SELECT * FROM session_message {} ORDER BY {}",
            session_filter(only),
            order
        ))?;
        let mut rows = stmt.query(rusqlite::params_from_iter(only))?;
        while let Some(row) = rows.next()? {
            let sid = sql_text(row, &["session_id", "sessionId", "session"])
                .unwrap_or_else(|| "default".to_string());
            let mid = sql_text(row, &["id"]).unwrap_or_default();
            let data = row_json_or_value(row, &["type", "role", "content", "text", "model"]);
            let raw_type = data
                .get("role")
                .or_else(|| data.get("type"))
                .or_else(|| data.get("kind"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| sql_text(row, &["type", "role"]))
                .unwrap_or_else(|| "assistant".to_string());
            let role = map_role(&raw_type);
            let model = extract_model(&data);
            let ts = data
                .get("timestamp")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| {
                    sql_text(row, &["time_created", "timeCreated", "created_at"])
                        .map(|s| maybe_ms_to_iso(&s))
                });
            let mut usage = if copies.is_copy(row, &sid) {
                MessageUsage::default()
            } else {
                MessageUsage::read(&data, role)
            };
            let content = extract_content(
                data.get("content")
                    .or_else(|| data.get("text"))
                    .or_else(|| data.get("message")),
            );

            let mut parts: Vec<Value> = Vec::new();
            for pstmt in link_stmts.iter_mut() {
                let mut prows = pstmt.query(params![mid])?;
                while let Some(prow) = prows.next()? {
                    let part = row_json_or_value(
                        prow,
                        &[
                            "id",
                            "type",
                            "text",
                            "tool",
                            "state",
                            "content",
                            "error",
                            "reasoning",
                            "name",
                        ],
                    );
                    parts.push(part);
                }
            }
            if link_stmts.is_empty() && session_parts_done.insert(sid.clone()) {
                for pstmt in session_stmts.iter_mut() {
                    let mut prows = pstmt.query(params![sid])?;
                    while let Some(prow) = prows.next()? {
                        let part = row_json_or_value(
                            prow,
                            &[
                                "type",
                                "text",
                                "tool",
                                "state",
                                "content",
                                "error",
                                "reasoning",
                                "name",
                            ],
                        );
                        parts.push(part);
                    }
                }
            }

            let entry = sessions.entry(sid.clone()).or_insert_with(|| {
                let mut s = ParsedSession::new(format!("opencode:{sid}"), "opencode");
                s.file_path = Some(key.to_string());
                s
            });
            let seq = seq_by_session.entry(sid.clone()).or_insert(0);
            let mut emitted = false;

            for part in &parts {
                append_part_events(
                    &mut entry.events,
                    seq,
                    part,
                    role,
                    model.clone(),
                    ts.clone(),
                    &mut usage,
                    &mut emitted,
                );
            }
            if !emitted && (!content.trim().is_empty() || parts.is_empty()) {
                *seq += 1;
                let mut ev = ParsedEvent::new(
                    *seq,
                    role,
                    if role == "tool" {
                        "tool_result"
                    } else {
                        "message"
                    },
                    content,
                );
                ev.timestamp = ts;
                ev.model = model;
                usage.move_to(&mut ev);
                entry.events.push(ev);
            } else if usage.tokens != (0, 0, 0, 0) {
                // The reply has thinking only.
                *seq += 1;
                let mut ev = ParsedEvent::new(*seq, "assistant", "usage", "");
                ev.timestamp = ts;
                ev.model = model;
                usage.move_to(&mut ev);
                entry.events.push(ev);
            }
        }
    } else {
        // No session_message table: stream parts directly into per-session events.
        let mut part_tables: Vec<String> = Vec::new();
        for t in ["session_part", "part"] {
            if table_exists(ext, t)? {
                part_tables.push(t.to_string());
            }
        }
        for table in part_tables {
            let mut stmt = ext.prepare(&format!(
                "SELECT * FROM \"{}\" {} ORDER BY rowid ASC",
                table,
                session_filter(only)
            ))?;
            let mut rows = stmt.query(rusqlite::params_from_iter(only))?;
            while let Some(row) = rows.next()? {
                let sid = sql_text(row, &["session_id", "sessionId"])
                    .unwrap_or_else(|| "default".to_string());
                let part = row_json_or_value(
                    row,
                    &[
                        "id",
                        "type",
                        "text",
                        "tool",
                        "state",
                        "content",
                        "error",
                        "reasoning",
                        "name",
                    ],
                );
                let entry = sessions.entry(sid.clone()).or_insert_with(|| {
                    let mut s = ParsedSession::new(format!("opencode:{sid}"), "opencode");
                    s.file_path = Some(key.to_string());
                    s
                });
                let seq = seq_by_session.entry(sid).or_insert(0);
                let mut usage = MessageUsage::default();
                let mut emitted = false;
                append_part_events(
                    &mut entry.events,
                    seq,
                    &part,
                    "assistant",
                    None,
                    None,
                    &mut usage,
                    &mut emitted,
                );
            }
        }
    }
    Ok(())
}

fn map_role(raw: &str) -> &'static str {
    let l = raw.to_lowercase();
    if l.contains("user") || l.contains("human") {
        "user"
    } else if l.contains("tool") || l.contains("function") || l.contains("result") {
        "tool"
    } else if l.contains("system") {
        "system"
    } else {
        "assistant"
    }
}

fn part_has_meaning(part: &Value) -> bool {
    let ptype = part.get("type").and_then(|v| v.as_str()).unwrap_or("");
    ptype == "tool" || part.get("tool").is_some()
}

#[allow(clippy::too_many_arguments)]
fn append_part_events(
    events: &mut Vec<ParsedEvent>,
    seq: &mut i64,
    part: &Value,
    default_role: &str,
    model: Option<String>,
    ts: Option<String>,
    usage: &mut MessageUsage,
    emitted: &mut bool,
) {
    let ptype = part.get("type").and_then(|v| v.as_str()).unwrap_or("text");
    let state = part.get("state");
    match ptype {
        "text" | "reasoning" | "thinking" | "message" => {
            let text = part
                .get("text")
                .and_then(|v| v.as_str())
                .or_else(|| part.get("reasoning").and_then(|v| v.as_str()))
                .or_else(|| part.get("content").and_then(|v| v.as_str()))
                .or_else(|| {
                    state
                        .and_then(|s| s.get("content").or_else(|| s.get("text")))
                        .and_then(|v| v.as_str())
                })
                .unwrap_or("");
            if text.trim().is_empty() && *emitted {
                return;
            }
            if ptype != "text" && ptype != "message" {
                if !text.trim().is_empty() {
                    *seq += 1;
                    let mut ev = ParsedEvent::new(*seq, "assistant", "thinking", text);
                    ev.timestamp = ts;
                    ev.model = model;
                    events.push(ev);
                }
                return;
            }
            *seq += 1;
            let role = if default_role == "user" && ptype == "text" {
                "user"
            } else {
                "assistant"
            };
            let mut ev = ParsedEvent::new(*seq, role, "message", text);
            ev.timestamp = ts;
            ev.model = model;
            usage.move_to(&mut ev);
            *emitted = true;
            events.push(ev);
        }
        "tool" | "tool_use" | "tool_call" => {
            let name = part
                .get("tool")
                .or_else(|| part.get("name"))
                .or_else(|| state.and_then(|s| s.get("tool").or_else(|| s.get("name"))))
                .and_then(|v| v.as_str())
                .unwrap_or("tool")
                .to_string();
            let input = state
                .and_then(|s| s.get("input").or_else(|| s.get("args")))
                .or_else(|| part.get("input").or_else(|| part.get("args")))
                .map(value_to_text)
                .unwrap_or_default();
            // Input/result live in the same part state; use the part id when
            // available, otherwise a structural per-part identifier.
            let call_id = part
                .get("id")
                .or_else(|| part.get("callID"))
                .or_else(|| part.get("callId"))
                .or_else(|| part.get("tool_call_id"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| format!("opencode:part:{}", s))
                .unwrap_or_else(|| format!("opencode:seq:{}", *seq + 1));
            // Newer versions keep the times beside the state.
            let time = |old: &str, new: &[&str]| {
                let old = state.map(|s| &s["time"][old]);
                let new = new.iter().map(|key| &part["time"][*key]);
                let ms = old.into_iter().chain(new).find_map(Value::as_i64)?;
                Some(maybe_ms_to_iso(&ms.to_string()))
            };
            *seq += 1;
            let mut ev = ParsedEvent::new(*seq, "assistant", "tool_use", input);
            ev.timestamp = time("start", &["ran", "created"]).or_else(|| ts.clone());
            ev.model = model.clone();
            ev.tool_name = Some(name);
            ev.tool_call_id = Some(call_id.clone());
            usage.move_to(&mut ev);
            *emitted = true;
            events.push(ev);

            let err = state
                .and_then(|s| s.get("error"))
                .map(|v| !v.is_null())
                .unwrap_or(false)
                || state
                    .and_then(|s| s.get("status"))
                    .and_then(|v| v.as_str())
                    .map(|s| {
                        let l = s.to_lowercase();
                        l.contains("error") || l.contains("fail")
                    })
                    .unwrap_or(false)
                || part.get("error").map(|v| !v.is_null()).unwrap_or(false);
            let output = state
                .and_then(|s| {
                    s.get("output")
                        .or_else(|| s.get("content"))
                        .or_else(|| s.get("error"))
                })
                .or_else(|| part.get("content").or_else(|| part.get("error")))
                .map(content_text)
                .unwrap_or_default();
            if !output.is_empty() || err {
                *seq += 1;
                let mut rev = ParsedEvent::new(*seq, "tool", "tool_result", output);
                rev.timestamp = time("end", &["completed"]).or(ts);
                rev.model = model;
                rev.tool_result_for = Some(call_id);
                rev.is_error = err;
                events.push(rev);
            }
        }
        "tool_result" | "toolResult" => {
            let out = part
                .get("content")
                .or_else(|| part.get("text"))
                .map(content_text)
                .unwrap_or_default();
            let err = part
                .get("is_error")
                .or_else(|| part.get("isError"))
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let result_for = part
                .get("toolCallId")
                .or_else(|| part.get("tool_call_id"))
                .or_else(|| part.get("toolUseId"))
                .or_else(|| part.get("callID"))
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .map(|s| format!("opencode:part:{}", s));
            *seq += 1;
            let mut ev = ParsedEvent::new(*seq, "tool", "tool_result", out);
            ev.timestamp = ts;
            ev.model = model;
            ev.tool_result_for = result_for;
            ev.is_error = err;
            *emitted = true;
            events.push(ev);
        }
        _ => {}
    }
}

fn row_to_value(row: &rusqlite::Row<'_>, text_cols: &[&str]) -> Value {
    let mut map = serde_json::Map::new();
    for col in text_cols {
        if let Ok(v) = row.get::<_, rusqlite::types::Value>(*col) {
            match v {
                rusqlite::types::Value::Text(s) => {
                    if *col == "state" || *col == "data" {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&s) {
                            map.insert((*col).to_string(), parsed);
                            continue;
                        }
                    }
                    map.insert((*col).to_string(), Value::String(s));
                }
                rusqlite::types::Value::Integer(i) => {
                    map.insert((*col).to_string(), json!(i));
                }
                rusqlite::types::Value::Real(f) => {
                    map.insert((*col).to_string(), json!(f));
                }
                rusqlite::types::Value::Null => {}
                _ => {}
            }
        }
    }
    Value::Object(map)
}

fn row_json_or_value(row: &rusqlite::Row<'_>, fallback_cols: &[&str]) -> Value {
    let data_val = row
        .get::<_, rusqlite::types::Value>("data")
        .ok()
        .and_then(|v| match v {
            rusqlite::types::Value::Text(s) => serde_json::from_str::<Value>(&s).ok(),
            _ => None,
        });
    let mut base = row_to_value(row, fallback_cols);
    if let Some(Value::Object(extra)) = data_val {
        if let Value::Object(ref mut map) = base {
            for (k, v) in extra {
                map.entry(k).or_insert(v);
            }
        }
    }
    base
}

fn extract_model(data: &Value) -> Option<String> {
    let m = data
        .get("modelID")
        .or_else(|| data.get("modelId"))
        .or_else(|| data.get("model"));
    let raw = match m {
        Some(Value::String(s)) => Some(s.clone()),
        Some(Value::Object(o)) => o
            .get("modelID")
            .or_else(|| o.get("modelId"))
            .or_else(|| o.get("id"))
            .or_else(|| o.get("name"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        _ => None,
    };
    raw.as_deref().and_then(normalize_model_name)
}

/// Usage of one reply, with the fields needed to price it. The rules are T3
/// Code's (MIT, see NOTICE).
#[derive(Default)]
struct MessageUsage {
    tokens: (i64, i64, i64, i64),
    rate_model: Option<String>,
    reported_cost: Option<f64>,
}

impl MessageUsage {
    fn read(data: &Value, role: &str) -> Self {
        let tokens = extract_tokens(data);
        if role != "assistant" || tokens == (0, 0, 0, 0) {
            return Self::default();
        }
        let text = |pointers: [&str; 3]| {
            pointers
                .iter()
                .find_map(|p| data.pointer(p)?.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or_default()
        };
        let model = text(["/model/id", "/model/modelID", "/modelID"]);
        let provider = text(["/model/providerID", "/providerID", "/provider"]);
        let gateway = ["opencode", "opencode-go"].contains(&provider);
        let free = gateway
            && (model.ends_with("-free")
                || (provider, model) == ("opencode", "big-pickle")
                || (provider, model) == ("opencode-go", "beam-contributor"));
        let rate_model = match (provider, model.split_once('/')) {
            ("opencode-go", None) => Some(format!("opencode_go/{model}")),
            ("nvidia", Some(("minimaxai", name))) => Some(format!("minimax/{name}")),
            ("nvidia", Some(("moonshotai", name))) => Some(format!("moonshot/{name}")),
            ("nvidia", Some(("z-ai", name))) => Some(format!("zai/{name}")),
            _ => None,
        };
        Self {
            tokens,
            rate_model,
            // OpenCode writes zero when it does not know the price, so zero
            // only counts for models that are free.
            reported_cost: data
                .get("cost")
                .and_then(Value::as_f64)
                .filter(|cost| *cost > 0.0 || (free && *cost == 0.0)),
        }
    }

    /// Put the usage on the first event of the reply; later ones get none.
    fn move_to(&mut self, event: &mut ParsedEvent) {
        let usage = std::mem::take(self);
        event.input_tokens = usage.tokens.0;
        event.output_tokens = usage.tokens.1;
        event.cache_read_tokens = usage.tokens.2;
        event.cache_write_tokens = usage.tokens.3;
        event.rate_model = usage.rate_model;
        event.reported_cost_usd = usage.reported_cost;
    }
}

/// Finds messages that a forked session copied from its parent. The copies
/// have new ids but keep their position and creation time.
#[derive(Default)]
struct ForkCopies {
    /// Session to its last copied position and creation time.
    forks: HashMap<String, (i64, i64)>,
}

impl ForkCopies {
    fn read(ext: &Connection) -> Result<Self> {
        let has = |table: &str, column: &str| -> Result<bool> {
            Ok(table_exists(ext, table)? && table_columns(ext, table)?.iter().any(|c| c == column))
        };
        if !has("session_message", "seq")? || !has("session_v2", "fork_boundary")? {
            return Ok(Self::default());
        }
        let mut stmt = ext.prepare(
            "SELECT fork.id, fork.time_created,
                (SELECT MAX(copied.seq) FROM session_message AS copied
                 WHERE copied.session_id = fork.fork_session_id
                   AND CASE json_extract(fork.fork_boundary, '$.type')
                     WHEN 'through' THEN copied.seq <= boundary.seq
                     WHEN 'before' THEN copied.seq < boundary.seq
                   END)
             FROM session_v2 AS fork
             JOIN session_message AS boundary
               ON boundary.session_id = fork.fork_session_id
              AND boundary.id = json_extract(fork.fork_boundary, '$.messageID')
             WHERE fork.fork_session_id IS NOT NULL AND json_valid(fork.fork_boundary)",
        )?;
        let mut rows = stmt.query([])?;
        let mut forks = HashMap::new();
        while let Some(r) = rows.next()? {
            if let Some(last) = r.get::<_, Option<i64>>(2)? {
                forks.insert(r.get(0)?, (last, r.get(1)?));
            }
        }
        Ok(Self { forks })
    }

    fn is_copy(&self, row: &rusqlite::Row<'_>, session: &str) -> bool {
        let Some((last_copied, forked_at)) = self.forks.get(session) else {
            return false;
        };
        let number = |column: &str| row.get::<_, i64>(column).ok();
        number("seq").is_some_and(|seq| seq <= *last_copied)
            && number("time_created").is_some_and(|created| created < *forked_at)
    }
}

fn extract_tokens(data: &Value) -> (i64, i64, i64, i64) {
    let Some(t) = data.get("tokens").or_else(|| data.get("usage")) else {
        return (0, 0, 0, 0);
    };
    let input = t
        .get("input")
        .or_else(|| t.get("input_tokens"))
        .or_else(|| t.get("inputTokens"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let output = t
        .get("output")
        .or_else(|| t.get("output_tokens"))
        .or_else(|| t.get("outputTokens"))
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    // Thinking is billed as output and counted apart from it.
    let output = output + t.get("reasoning").and_then(|v| v.as_i64()).unwrap_or(0);
    let cache = t.get("cache");
    let cr = cache
        .and_then(|c| c.get("read"))
        .and_then(|v| v.as_i64())
        .or_else(|| t.get("cache_read").and_then(|v| v.as_i64()))
        .or_else(|| t.get("cache_read_tokens").and_then(|v| v.as_i64()))
        .unwrap_or(0);
    let cw = cache
        .and_then(|c| c.get("write"))
        .and_then(|v| v.as_i64())
        .or_else(|| t.get("cache_write").and_then(|v| v.as_i64()))
        .or_else(|| t.get("cache_write_tokens").and_then(|v| v.as_i64()))
        .unwrap_or(0);
    (input, output, cr, cw)
}

fn extract_content(v: Option<&Value>) -> String {
    let Some(v) = v else {
        return String::new();
    };
    if let Some(s) = v.as_str() {
        return s.to_string();
    }
    if let Some(arr) = v.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                parts.push(s.to_string());
            } else if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                parts.push(t.to_string());
            }
        }
        return parts.join("\n");
    }
    if let Some(t) = v.get("text").and_then(|v| v.as_str()) {
        return t.to_string();
    }
    if let Some(t) = v.get("content").and_then(|v| v.as_str()) {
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

fn maybe_ms_to_iso(raw: &str) -> String {
    if let Ok(n) = raw.parse::<i64>() {
        let ms = if n < 10_000_000_000 { n * 1000 } else { n };
        if let Some(dt) = DateTime::<Utc>::from_timestamp_millis(ms) {
            return dt.to_rfc3339();
        }
    }
    raw.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::{count, memory_db};

    #[test]
    fn normalizes_raw_json_model_identifier() {
        let data = serde_json::json!({
            "modelID": "{\"id\":\"deepseek-v4-pro\",\"providerID\":\"deepseek\"}"
        });
        assert_eq!(extract_model(&data), Some("deepseek-v4-pro".to_string()));

        let obj = serde_json::json!({
            "model": {"id": "gemini-4-neon-medium", "providerID": "google"}
        });
        assert_eq!(
            extract_model(&obj),
            Some("gemini-4-neon-medium".to_string())
        );
    }

    #[test]
    fn usage_follows_the_provider_rules() {
        let read = |provider: &str, model: &str, cost: f64| {
            let data = json!({"providerID": provider, "modelID": model, "cost": cost,
                "tokens": {"input": 10, "output": 4, "reasoning": 3}});
            MessageUsage::read(&data, "assistant")
        };
        let paid = read("opencode-go", "glm-5.3", 0.5);
        assert_eq!(paid.tokens, (10, 7, 0, 0), "thinking is output");
        assert_eq!(paid.rate_model.as_deref(), Some("opencode_go/glm-5.3"));
        assert_eq!(paid.reported_cost, Some(0.5));
        // Zero means "unknown", except for the gateway's free models.
        assert_eq!(read("fireworks", "auto", 0.0).reported_cost, None);
        assert_eq!(read("opencode", "beam-free", 0.0).reported_cost, Some(0.0));
        assert_eq!(
            read("nvidia", "z-ai/glm-5.3", 0.0).rate_model.as_deref(),
            Some("zai/glm-5.3")
        );
        let question = json!({"tokens": {"input": 10}});
        assert_eq!(MessageUsage::read(&question, "user").tokens, (0, 0, 0, 0));
    }

    #[test]
    fn a_fork_does_not_count_the_messages_it_copied() {
        let dir = std::env::temp_dir().join(format!("palinex_oc_fork_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db = Connection::open(dir.join("opencode.db")).unwrap();
        db.execute_batch(
            r#"CREATE TABLE session_v2 (id TEXT, title TEXT, time_created INTEGER,
                                        fork_session_id TEXT, fork_boundary TEXT);
               CREATE TABLE session_message (id TEXT, session_id TEXT, type TEXT, seq INTEGER,
                                             time_created INTEGER, data TEXT);
               INSERT INTO session_v2 VALUES
                 ('parent', 'P', 1767225600000, NULL, NULL),
                 ('fork', 'F', 1767225700000, 'parent', '{"type":"through","messageID":"p1"}');"#,
        )
        .unwrap();
        let reply = r#"{"role":"assistant","modelID":"auto","text":"x","tokens":{"input":100}}"#;
        for (id, session, seq, time) in [
            ("p1", "parent", 1, 1_767_225_601_000i64),
            ("p2", "parent", 2, 1_767_225_602_000),
            ("f1", "fork", 1, 1_767_225_601_000),
            ("f2", "fork", 2, 1_767_225_701_000),
        ] {
            db.execute(
                "INSERT INTO session_message VALUES (?1, ?2, 'assistant', ?3, ?4, ?5)",
                params![id, session, seq, time, reply],
            )
            .unwrap();
        }
        drop(db);
        let mut conn = memory_db();
        index_opencode_dir(&mut conn, &dir, &mut ScanSummary::default()).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let tokens = |session: &str| -> i64 {
            conn.query_row(
                "SELECT input_tokens FROM sessions WHERE id = ?1",
                [format!("opencode:{session}")],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!((tokens("parent"), tokens("fork")), (200, 100));
    }

    #[test]
    fn indexes_synthetic_opencode_v1_sqlite() {
        let dir =
            std::env::temp_dir().join(format!("palinex_opencode_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("opencode.db");
        {
            let db = Connection::open(&db_path).unwrap();
            db.execute_batch(
                "CREATE TABLE session (id TEXT PRIMARY KEY, directory TEXT, title TEXT, time_created INTEGER, time_updated INTEGER);
                 CREATE TABLE message (id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, data TEXT);
                 CREATE TABLE part (id TEXT PRIMARY KEY, message_id TEXT, data TEXT);",
            )
            .unwrap();
            db.execute(
                "INSERT INTO session VALUES ('oc-1', '/tmp/synthetic-oc', 'Fix bug', 1767225600000, 1767225660000)",
                [],
            )
            .unwrap();
            db.execute(
                "INSERT INTO message VALUES ('m1', 'oc-1', 1767225600000, ?1)",
                [r#"{"role":"user","content":"Fix bug"}"#],
            )
            .unwrap();
            db.execute(
                "INSERT INTO message VALUES ('m2', 'oc-1', 1767225605000, ?1)",
                [r#"{"role":"assistant","modelID":"claude-sonnet-4","tokens":{"input":120,"output":30,"cache":{"read":10,"write":5}}}"#],
            )
            .unwrap();
            db.execute(
                "INSERT INTO part VALUES ('p1', 'm2', ?1)",
                [r#"{"type":"text","text":"Let me check"}"#],
            )
            .unwrap();
            db.execute(
                "INSERT INTO part VALUES ('p2', 'm2', ?1)",
                [r#"{"type":"tool","tool":"read","state":{"input":{"path":"a"},"output":"ok","status":"completed","time":{"start":1767225605000,"end":1767225607500}}}"#],
            )
            .unwrap();
            db.execute(
                "INSERT INTO message VALUES ('m3', 'oc-1', 1767225610000, ?1)",
                [r#"{"role":"user","content":"No, that's wrong, try again"}"#],
            )
            .unwrap();
            db.execute(
                "INSERT INTO message VALUES ('m4', 'oc-1', 1767225615000, ?1)",
                [r#"{"role":"assistant","modelID":"claude-sonnet-4","tokens":{"input":80,"output":20}}"#],
            )
            .unwrap();
            db.execute(
                "INSERT INTO part VALUES ('p3', 'm4', ?1)",
                [r#"{"type":"tool","tool":"shell","state":{"input":{"cmd":"cargo test"},"error":"exit 1"},"time":{"created":1767225615000,"completed":1767225616000}}"#],
            )
            .unwrap();
        }

        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_opencode_dir(&mut conn, &dir, &mut summary).unwrap();

        assert!(summary.errors.is_empty(), "errors: {:?}", summary.errors);
        assert_eq!(summary.sessions_indexed, 1);
        assert_eq!(count(&conn, "sessions"), 1);
        assert!(count(&conn, "events") >= 5);
        assert_eq!(count(&conn, "events_fts"), count(&conn, "events"));
        assert_eq!(count(&conn, "tool_calls"), 2);
        assert_eq!(count(&conn, "model_usage"), 1);
        let ended: String = conn
            .query_row(
                "SELECT GROUP_CONCAT(timestamp) FROM events WHERE event_type = 'tool_result'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            ended,
            "2026-01-01T00:00:07.500+00:00,2026-01-01T00:00:16+00:00"
        );

        let (cwd, corr, err): (String, i64, i64) = conn
            .query_row(
                "SELECT cwd, correction_signals, error_signals FROM sessions WHERE id = 'opencode:oc-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(cwd, "/tmp/synthetic-oc");
        assert_eq!(corr, 1);
        assert_eq!(err, 1);

        let (read_err, shell_err): (i64, i64) = conn
            .query_row(
                "SELECT (SELECT is_error FROM tool_calls WHERE tool_name = 'read'), (SELECT is_error FROM tool_calls WHERE tool_name = 'shell')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(read_err, 0);
        assert_eq!(shell_err, 1);

        // Re-scan skips unchanged DB.
        let mut summary2 = ScanSummary::default();
        index_opencode_dir(&mut conn, &dir, &mut summary2).unwrap();
        assert_eq!(summary2.files_skipped, 1);
        assert_eq!(summary2.sessions_indexed, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
