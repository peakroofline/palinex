use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::{
    fingerprint_changed, mark_fingerprint_indexed, open_external_sqlite_readonly,
    persist_parsed_session, sqlite_fingerprint, table_exists, ParsedEvent, ParsedSession,
    ScanSummary,
};

pub fn index_cursor_dir(
    conn: &mut Connection,
    root: &Path,
    summary: &mut ScanSummary,
) -> Result<()> {
    let Some(db_path) = resolve_state_db(root) else {
        return Ok(());
    };
    let key = db_path.to_string_lossy().to_string();
    let (size, mtime) = sqlite_fingerprint(&db_path);
    if !fingerprint_changed(conn, &key, size, mtime)? {
        summary.files_skipped += 1;
        return Ok(());
    }

    let ext = open_external_sqlite_readonly(&db_path)?;
    if !table_exists(&ext, "cursorDiskKV")? {
        // Unknown / newer schema: skip gracefully.
        mark_fingerprint_indexed(conn, &key, "cursor", size, mtime)?;
        return Ok(());
    }

    let workspace_map = read_workspace_map(root);

    let mut composers: BTreeMap<String, Value> = BTreeMap::new();
    {
        let mut stmt = ext.prepare(
            "SELECT key, value FROM cursorDiskKV WHERE key >= 'composerData:' AND key < 'composerData;'",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(row) = rows.next()? {
            let key_str: String = row.get(0)?;
            let Some(data) = row_value_json(row, 1) else {
                continue;
            };
            let composer_id = key_str
                .strip_prefix("composerData:")
                .map(|s| s.to_string())
                .or_else(|| {
                    data.get("composerId")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or_default();
            if !composer_id.is_empty() {
                composers.insert(composer_id, data);
            }
        }
    }

    for (composer_id, comp) in &composers {
        let mut session = ParsedSession::new(format!("cursor:{composer_id}"), "cursor");
        session.file_path = Some(key.clone());
        session.title = comp
            .get("name")
            .or_else(|| comp.get("title"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string());
        session.primary_model = comp
            .get("modelConfig")
            .and_then(|m| m.get("modelName").or_else(|| m.get("modelId")))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                comp.get("model")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            });
        let created = comp
            .get("createdAt")
            .or_else(|| comp.get("created_at"))
            .and_then(epoch_value_to_ms);
        if let Some(ms) = created {
            session.started_at = ms_to_iso(ms);
        }
        session.cwd = comp
            .get("cwd")
            .or_else(|| comp.get("workspaceFolder"))
            .or_else(|| comp.get("workspacePath"))
            .or_else(|| comp.get("workspace"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .or_else(|| {
                comp.get("workspaceId")
                    .or_else(|| comp.get("workspaceIdentifier"))
                    .and_then(|v| v.as_str())
                    .and_then(|hash| workspace_map.get(hash).cloned())
            });

        // Fetch only this composer's bubbles via an index range scan so memory stays flat.
        let lower = format!("bubbleId:{}:", composer_id);
        let upper = format!("bubbleId:{};", composer_id);
        let mut list: Vec<(i64, String, Value)> = Vec::new();
        {
            let mut stmt =
                ext.prepare("SELECT key, value FROM cursorDiskKV WHERE key >= ?1 AND key < ?2")?;
            let mut rows = stmt.query(params![lower, upper])?;
            while let Some(row) = rows.next()? {
                let key_str: String = row.get(0)?;
                let Some(data) = row_value_json(row, 1) else {
                    continue;
                };
                let bubble_id = key_str.splitn(3, ':').nth(2).unwrap_or("").to_string();
                let created = extract_bubble_timestamp(&data).unwrap_or(0);
                list.push((created, bubble_id, data));
            }
        }
        if list.is_empty() {
            continue;
        }
        list.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        // Bubbles without a usable clock time take the time of the bubble before
        // them (or after them, when none precedes), so events keep one timeline.
        let known_ts: Vec<Option<String>> = list
            .iter()
            .map(|(created, _, _)| {
                if *created > 0 {
                    ms_to_iso(*created)
                } else {
                    None
                }
            })
            .collect();
        let mut previous_ts: Vec<Option<String>> = vec![None; list.len()];
        let mut cursor_ts = session.started_at.clone();
        for (idx, ts) in known_ts.iter().enumerate() {
            if ts.is_some() {
                cursor_ts = ts.clone();
            }
            previous_ts[idx] = cursor_ts.clone();
        }
        let mut next_ts: Vec<Option<String>> = vec![None; list.len()];
        let mut upcoming: Option<String> = None;
        for (idx, ts) in known_ts.iter().enumerate().rev() {
            if ts.is_some() {
                upcoming = ts.clone();
            }
            next_ts[idx] = upcoming.clone();
        }
        let latest_known = known_ts.iter().flatten().max().cloned();

        let mut seq = 0i64;
        for (idx, (_created, _bid, data)) in list.into_iter().enumerate() {
            let bubble_type = data.get("type").and_then(|v| v.as_i64()).unwrap_or(0);
            let role = match bubble_type {
                1 => "user",
                2 => "assistant",
                _ => data
                    .get("role")
                    .and_then(|v| v.as_str())
                    .map(|r| if r == "user" { "user" } else { "assistant" })
                    .unwrap_or("assistant"),
            };
            let ts = known_ts[idx]
                .clone()
                .or_else(|| previous_ts[idx].clone())
                .or_else(|| next_ts[idx].clone());
            let text = extract_bubble_text(&data);
            let model = data
                .get("modelInfo")
                .and_then(|m| m.get("modelName"))
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| session.primary_model.clone());
            let (in_tok, out_tok, cache_r, cache_w) = extract_bubble_usage(&data);

            if role == "user" && session.title.is_none() && !text.trim().is_empty() {
                session.title = Some(
                    text.lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(120)
                        .collect(),
                );
            }

            if !text.trim().is_empty() {
                seq += 1;
                let mut ev = ParsedEvent::new(
                    seq,
                    role,
                    "message",
                    text.chars().take(16_000).collect::<String>(),
                );
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                ev.input_tokens = in_tok;
                ev.output_tokens = out_tok;
                ev.cache_read_tokens = cache_r;
                ev.cache_write_tokens = cache_w;
                session.events.push(ev);
            }

            if let Some(tool) = data.get("toolFormerData") {
                if let Some(name) = tool
                    .get("name")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    let params = tool
                        .get("params")
                        .or_else(|| tool.get("rawArgs"))
                        .or_else(|| tool.get("input"))
                        .map(value_to_text)
                        .unwrap_or_default();
                    let call_id = tool
                        .get("id")
                        .or_else(|| tool.get("toolCallId"))
                        .or_else(|| tool.get("callId"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| format!("cursor:seq:{}", seq + 1));
                    seq += 1;
                    let mut use_ev = ParsedEvent::new(
                        seq,
                        "assistant",
                        "tool_use",
                        params.chars().take(4_000).collect::<String>(),
                    );
                    use_ev.timestamp = ts.clone();
                    use_ev.model = model.clone();
                    use_ev.tool_name = Some(name.to_string());
                    use_ev.tool_call_id = Some(call_id.clone());
                    session.events.push(use_ev);

                    let result = tool
                        .get("result")
                        .or_else(|| tool.get("output"))
                        .map(value_to_text)
                        .unwrap_or_default();
                    let status = tool.get("status").and_then(|v| v.as_str()).unwrap_or("");
                    let is_err = status.to_lowercase().contains("error")
                        || status.to_lowercase().contains("fail")
                        || tool.get("error").map(|v| !v.is_null()).unwrap_or(false);
                    if !result.is_empty() || is_err {
                        seq += 1;
                        let mut res_ev = ParsedEvent::new(
                            seq,
                            "tool",
                            "tool_result",
                            result.chars().take(4_000).collect::<String>(),
                        );
                        res_ev.timestamp = ts.clone();
                        res_ev.model = model;
                        res_ev.tool_result_for = Some(call_id);
                        res_ev.is_error = is_err;
                        session.events.push(res_ev);
                    }
                }
            }
        }
        if session.ended_at.is_none() {
            session.ended_at = latest_known.or_else(|| previous_ts.last().cloned().flatten());
        }
        if session.events.is_empty() {
            continue;
        }
        persist_parsed_session(conn, session, summary)?;
    }

    mark_fingerprint_indexed(conn, &key, "cursor", size, mtime)?;
    summary.files_scanned += 1;
    Ok(())
}

fn resolve_state_db(root: &Path) -> Option<PathBuf> {
    if root.is_file() {
        return Some(root.to_path_buf());
    }
    let candidates = [
        root.join("globalStorage").join("state.vscdb"),
        root.join("state.vscdb"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

fn read_workspace_map(root: &Path) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let ws_root = root.join("workspaceStorage");
    let Ok(entries) = std::fs::read_dir(&ws_root) else {
        return map;
    };
    for entry in entries.flatten() {
        let hash = entry.file_name().to_string_lossy().to_string();
        let ws_json = entry.path().join("workspace.json");
        if let Ok(text) = std::fs::read_to_string(&ws_json) {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                if let Some(folder) = v.get("folder").and_then(|f| f.as_str()) {
                    let path = folder.strip_prefix("file://").unwrap_or(folder);
                    let decoded = path.replace("%20", " ");
                    map.insert(hash, decoded);
                }
            }
        }
    }
    map
}

fn row_value_json(row: &rusqlite::Row<'_>, idx: usize) -> Option<Value> {
    let raw = row.get::<_, rusqlite::types::Value>(idx).ok()?;
    match raw {
        rusqlite::types::Value::Text(s) => serde_json::from_str::<Value>(&s).ok(),
        rusqlite::types::Value::Blob(b) => {
            let s = String::from_utf8(b).ok()?;
            serde_json::from_str::<Value>(&s).ok()
        }
        _ => None,
    }
}

fn extract_bubble_text(data: &Value) -> String {
    if let Some(t) = data.get("text").and_then(|v| v.as_str()) {
        if !t.trim().is_empty() {
            return t.to_string();
        }
    }
    if let Some(t) = data.get("rawText").and_then(|v| v.as_str()) {
        if !t.trim().is_empty() {
            return t.to_string();
        }
    }
    if let Some(c) = data.get("content") {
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
                }
            }
            return parts.join("\n");
        }
    }
    String::new()
}

fn extract_bubble_usage(data: &Value) -> (i64, i64, i64, i64) {
    let usage = data
        .get("tokenCount")
        .or_else(|| data.get("tokens"))
        .or_else(|| data.get("usage"));
    let get = |keys: &[&str]| -> i64 {
        keys.iter()
            .find_map(|k| usage.and_then(|u| u.get(*k)).and_then(|v| v.as_i64()))
            .unwrap_or(0)
    };
    (
        get(&["inputTokens", "input_tokens", "input"]),
        get(&["outputTokens", "output_tokens", "output"]),
        get(&["cacheReadTokens", "cache_read_tokens", "cacheRead"]),
        get(&["cacheWriteTokens", "cache_write_tokens", "cacheWrite"]),
    )
}

fn value_to_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn extract_bubble_timestamp(data: &Value) -> Option<i64> {
    for key in ["createdAt", "timestamp", "created_at", "unixTimestamp"] {
        if let Some(ms) = data.get(key).and_then(epoch_value_to_ms) {
            return Some(ms);
        }
    }
    // `timingInfo` mixes real epoch times (`clientRpcSendTime`) with monotonic
    // uptime values (`clientStartTime`). Only plausible epoch times are used.
    let timing = data.get("timingInfo")?;
    for key in [
        "clientRpcSendTime",
        "clientEndTime",
        "clientSettleTime",
        "serverRpcSendTime",
        "serverEndTime",
        "serverSettleTime",
    ] {
        if let Some(ms) = timing.get(key).and_then(epoch_value_to_ms) {
            return Some(ms);
        }
    }
    None
}

/// 2000-01-01T00:00:00Z. Anything earlier comes from an uptime or counter, not a clock.
const MIN_PLAUSIBLE_EPOCH_MS: i64 = 946_684_800_000;

fn plausible_epoch_ms(ms: i64) -> Option<i64> {
    let horizon = Utc::now().timestamp_millis() + 86_400_000;
    if (MIN_PLAUSIBLE_EPOCH_MS..=horizon).contains(&ms) {
        Some(ms)
    } else {
        None
    }
}

fn epoch_number_to_ms(n: f64) -> Option<i64> {
    if !n.is_finite() || n <= 0.0 {
        return None;
    }
    let ms = if n < 100_000_000_000.0 {
        (n * 1000.0).round() as i64
    } else {
        n.round() as i64
    };
    plausible_epoch_ms(ms)
}

fn epoch_value_to_ms(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_f64().and_then(epoch_number_to_ms),
        Value::String(s) => {
            let text = s.trim();
            if text.is_empty() {
                return None;
            }
            if let Ok(n) = text.parse::<f64>() {
                if let Some(ms) = epoch_number_to_ms(n) {
                    return Some(ms);
                }
            }
            if let Ok(dt) = DateTime::parse_from_rfc3339(text) {
                return plausible_epoch_ms(dt.timestamp_millis());
            }
            for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f"] {
                if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(text, format) {
                    return plausible_epoch_ms(naive.and_utc().timestamp_millis());
                }
            }
            None
        }
        _ => None,
    }
}

fn ms_to_iso(ms: i64) -> Option<String> {
    let ms = plausible_epoch_ms(ms)?;
    DateTime::<Utc>::from_timestamp_millis(ms).map(|dt| dt.to_rfc3339())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::{count, memory_db};

    #[test]
    fn indexes_synthetic_cursor_state_vscdb() {
        let dir = std::env::temp_dir().join(format!("palinex_cursor_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let global = dir.join("globalStorage");
        std::fs::create_dir_all(&global).unwrap();
        let db_path = global.join("state.vscdb");
        {
            let db = Connection::open(&db_path).unwrap();
            db.execute_batch("CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value TEXT);")
                .unwrap();
            db.execute(
                "INSERT INTO cursorDiskKV VALUES ('composerData:comp-1', ?1)",
                [r#"{"composerId":"comp-1","name":"Add feature","createdAt":1767225600000,"workspaceFolder":"/tmp/synthetic-cursor","modelConfig":{"modelName":"claude-sonnet-4"}}"#],
            )
            .unwrap();
            db.execute(
                "INSERT INTO cursorDiskKV VALUES ('bubbleId:comp-1:b1', ?1)",
                [r#"{"type":1,"text":"Add a feature","createdAt":1767225601000}"#],
            )
            .unwrap();
            db.execute(
                "INSERT INTO cursorDiskKV VALUES ('bubbleId:comp-1:b2', ?1)",
                [r#"{"type":2,"text":"Let me edit the file","createdAt":1767225602000,"tokenCount":{"inputTokens":100,"outputTokens":40},"toolFormerData":{"name":"edit_file","params":{"path":"a.rs"},"result":"failed","status":"error"}}"#],
            )
            .unwrap();
            db.execute(
                "INSERT INTO cursorDiskKV VALUES ('bubbleId:comp-1:b3', ?1)",
                [r#"{"type":1,"text":"No, that's wrong, revert","createdAt":1767225603000}"#],
            )
            .unwrap();
        }

        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_cursor_dir(&mut conn, &dir, &mut summary).unwrap();

        assert_eq!(summary.sessions_indexed, 1);
        assert_eq!(count(&conn, "sessions"), 1);
        assert_eq!(count(&conn, "events"), 5);
        assert_eq!(count(&conn, "events_fts"), 5);
        assert_eq!(count(&conn, "tool_calls"), 1);
        assert_eq!(count(&conn, "model_usage"), 1);

        let (cwd, corr): (String, i64) = conn
            .query_row(
                "SELECT cwd, correction_signals FROM sessions WHERE id = 'cursor:comp-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(cwd, "/tmp/synthetic-cursor");
        assert_eq!(corr, 1);

        let tool_error: i64 = conn
            .query_row(
                "SELECT is_error FROM tool_calls WHERE tool_name = 'edit_file'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tool_error, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_iso_dates_and_ignores_monotonic_timing_values() {
        let dir =
            std::env::temp_dir().join(format!("palinex_cursor_dates_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let global = dir.join("globalStorage");
        std::fs::create_dir_all(&global).unwrap();
        let db_path = global.join("state.vscdb");
        {
            let db = Connection::open(&db_path).unwrap();
            db.execute_batch("CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value TEXT);")
                .unwrap();
            db.execute(
                "INSERT INTO cursorDiskKV VALUES ('composerData:comp-dates', ?1)",
                [r#"{"composerId":"comp-dates","name":"Dates","createdAt":"2026-01-01T10:00:00.000Z","workspaceFolder":"/tmp/dates"}"#],
            )
            .unwrap();
            db.execute(
                "INSERT INTO cursorDiskKV VALUES ('bubbleId:comp-dates:b1', ?1)",
                [r#"{"type":1,"text":"first","createdAt":"2026-01-01T10:00:01.000Z"}"#],
            )
            .unwrap();
            db.execute(
                "INSERT INTO cursorDiskKV VALUES ('bubbleId:comp-dates:b2', ?1)",
                [r#"{"type":2,"text":"reply","timingInfo":{"clientStartTime":101191.9,"clientRpcSendTime":1767261602000},"tokenCount":{"inputTokens":100,"outputTokens":40}}"#],
            )
            .unwrap();
            db.execute(
                "INSERT INTO cursorDiskKV VALUES ('bubbleId:comp-dates:b3', ?1)",
                [r#"{"type":1,"text":"no clock"}"#],
            )
            .unwrap();
        }

        let mut conn = memory_db();
        index_cursor_dir(&mut conn, &dir, &mut ScanSummary::default()).unwrap();

        let (started, ended): (String, String) = conn
            .query_row(
                "SELECT started_at, ended_at FROM sessions WHERE id = 'cursor:comp-dates'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(started.starts_with("2026-01-01T10:00:00"));
        assert!(ended.starts_with("2026-01-01T10:00:02"));
        let (old, missing): (i64, i64) = conn
            .query_row(
                "SELECT COALESCE(SUM(CASE WHEN timestamp < '2020-01-01' THEN 1 ELSE 0 END), 0),
                        COALESCE(SUM(CASE WHEN timestamp IS NULL OR timestamp = '' THEN 1 ELSE 0 END), 0)
                 FROM events",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(old, 0);
        assert_eq!(missing, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
