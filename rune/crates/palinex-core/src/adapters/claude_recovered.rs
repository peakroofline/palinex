//! Usage of Claude Code sessions whose log file no longer exists.
//!
//! Claude Code deletes old logs. Palinex keeps what it has indexed, but it
//! cannot see sessions deleted before its first scan. T3 Code stores token
//! counts per response and keeps them after the log is gone, so when its cache
//! is present on this machine, those sessions are restored from it. Only
//! counts, models and times exist there; the conversation itself is lost.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

use super::claude::{claim_responses, is_claude_subagent_path};
use super::{
    persist_parsed_session, source_parser_version, ParsedEvent, ParsedSession, ScanSummary,
};

const NOTE: &str =
    "Usage restored from T3 Code. Claude Code deleted this session's log, so its messages are not available.";

/// One response: the fields of T3 Code's cache record that matter here.
struct Response {
    time_ms: i64,
    model: String,
    input: i64,
    cache_read: i64,
    cache_write: i64,
    cache_write_1h: i64,
    output: i64,
    key: String,
    reported_cost: Option<f64>,
    fast: bool,
}

impl Response {
    fn cost(&self) -> Option<f64> {
        crate::rates::table().cost(&crate::rates::Usage {
            model: &self.model,
            input: self.input,
            output: self.output,
            cache_read: self.cache_read,
            cache_write: self.cache_write,
            cache_write_1h: self.cache_write_1h,
            speed: self.fast.then_some("fast"),
            reported_cost: self.reported_cost,
            ..Default::default()
        })
    }

    fn timestamp(&self) -> Option<String> {
        chrono::DateTime::from_timestamp_millis(self.time_ms)
            .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
    }
}

/// Replace the token counts of an indexed session and leave its messages,
/// tool calls and errors as they are.
fn replace_usage(conn: &mut Connection, session_id: &str, responses: &[&Response]) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute(
        "UPDATE events SET input_tokens = 0, output_tokens = 0, cache_read_tokens = 0,
             cache_write_tokens = 0, cache_write_1h_tokens = 0, cost_usd = NULL
         WHERE session_id = ?1",
        params![session_id],
    )?;
    tx.execute(
        "DELETE FROM model_usage WHERE session_id = ?1",
        params![session_id],
    )?;
    // Input, output, cache read, cache write, 1-hour cache write, responses;
    // then cost.
    let mut by_model_day: HashMap<(String, String), ([i64; 6], Option<f64>)> = HashMap::new();
    for response in responses {
        let Some(time) = response.timestamp() else {
            continue;
        };
        let cost = response.cost();
        // The first assistant event from this moment on, else the last one.
        tx.execute(
            "UPDATE events SET model = ?3, input_tokens = input_tokens + ?4,
                 output_tokens = output_tokens + ?5, cache_read_tokens = cache_read_tokens + ?6,
                 cache_write_tokens = cache_write_tokens + ?7,
                 cache_write_1h_tokens = cache_write_1h_tokens + ?8,
                 cost_usd = COALESCE(cost_usd + ?9, cost_usd, ?9)
             WHERE id = COALESCE(
                 (SELECT id FROM events WHERE session_id = ?1 AND role = 'assistant'
                    AND timestamp >= ?2 ORDER BY timestamp, seq LIMIT 1),
                 (SELECT id FROM events WHERE session_id = ?1 AND role = 'assistant'
                    ORDER BY timestamp DESC, seq DESC LIMIT 1))",
            params![
                session_id,
                time,
                response.model,
                response.input,
                response.output,
                response.cache_read,
                response.cache_write,
                response.cache_write_1h,
                cost
            ],
        )?;
        let (total, total_cost) = by_model_day
            .entry((response.model.clone(), time[..10].to_string()))
            .or_default();
        for (sum, value) in total.iter_mut().zip([
            response.input,
            response.output,
            response.cache_read,
            response.cache_write,
            response.cache_write_1h,
            1,
        ]) {
            *sum += value;
        }
        if let Some(cost) = cost {
            *total_cost.get_or_insert(0.0) += cost;
        }
    }
    for ((model, day), ([input, output, read, write, write_1h, turns], cost)) in by_model_day {
        tx.execute(
            "INSERT INTO model_usage (session_id, model, day, input_tokens, output_tokens,
                 cache_read_tokens, cache_write_tokens, cache_write_1h_tokens, turns,
                 estimated_cost_usd, pricing_source, pricing_version, pricing_status,
                 pricing_coverage)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                session_id,
                model,
                day,
                input,
                output,
                read,
                write,
                write_1h,
                turns,
                cost.unwrap_or(0.0),
                crate::pricing::USAGE_PRICING_SOURCE,
                crate::pricing::usage_pricing_version(),
                crate::pricing::usage_status(cost.is_some()),
                if cost.is_some() { 1.0 } else { 0.0 }
            ],
        )?;
    }
    for column in [
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
        "estimated_cost_usd",
    ] {
        tx.execute(
            &format!(
                "UPDATE sessions SET {column} =
                     (SELECT COALESCE(SUM({column}), 0) FROM model_usage WHERE session_id = ?1)
                 WHERE id = ?1"
            ),
            params![session_id],
        )?;
    }
    tx.execute(
        "UPDATE file_index SET parser_version = ?2
         WHERE file_path = (SELECT file_path FROM sessions WHERE id = ?1)",
        params![session_id, source_parser_version("claude_code")],
    )?;
    tx.commit()?;
    Ok(())
}

/// The newest `usage-scan-cache-v<n>.json` in T3 Code's data folder.
fn newest_cache(home: &Path) -> Option<PathBuf> {
    std::fs::read_dir(home.join(".t3").join("userdata"))
        .ok()?
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let version: u32 = name
                .strip_prefix("usage-scan-cache-v")?
                .strip_suffix(".json")?
                .parse()
                .ok()?;
            Some((version, e.path()))
        })
        .max_by_key(|(version, _)| *version)
        .map(|(_, path)| path)
}

/// Claude Code names a project's log folder after its path, with every other
/// character replaced by `-`.
fn folder_name(path: &str) -> String {
    path.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Log folder name to project path, from Claude Code's own project list.
fn known_projects(home: &Path) -> HashMap<String, String> {
    std::fs::read_to_string(home.join(".claude.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|config| {
            Some(
                config
                    .get("projects")?
                    .as_object()?
                    .keys()
                    .map(|path| (folder_name(path), path.clone()))
                    .collect(),
            )
        })
        .unwrap_or_default()
}

fn parse_response(record: &Value, models: &[Value]) -> Option<Response> {
    let field = |i: usize| record.get(i).and_then(Value::as_i64).unwrap_or(0);
    Some(Response {
        time_ms: record.get(0)?.as_i64()?,
        model: models.get(field(1) as usize)?.as_str()?.to_string(),
        input: field(3),
        cache_read: field(4),
        cache_write: field(5),
        output: field(6),
        // "message:request", the same pair the log reader uses.
        key: record.get(8)?.as_str()?.replacen(':', "\u{1f}", 1),
        cache_write_1h: field(13),
        reported_cost: record.get(9).and_then(Value::as_f64),
        fast: field(10) == 1,
    })
}

/// Restore deleted sessions recorded under `root` (`~/.claude/projects`).
pub fn index_recovered_usage(
    conn: &mut Connection,
    root: &Path,
    summary: &mut ScanSummary,
) -> Result<()> {
    let Some(home) = root.parent().and_then(Path::parent) else {
        return Ok(());
    };
    let Some(cache) = newest_cache(home)
        .and_then(|path| std::fs::read_to_string(path).ok())
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
    else {
        return Ok(());
    };
    let empty = Vec::new();
    let list = |name: &str| cache.get(name).and_then(Value::as_array).unwrap_or(&empty);
    let (models, sessions) = (list("models"), list("sessions"));
    let Some(files) = cache.get("files").and_then(Value::as_object) else {
        return Ok(());
    };
    let projects = known_projects(home);

    for (path, file) in files {
        let log = Path::new(path);
        if file.get("p").and_then(Value::as_str) != Some("claude")
            || !log.starts_with(root)
            || log.exists()
        {
            continue;
        }
        let records: Vec<&Value> = ["r", "t"]
            .iter()
            .filter_map(|k| file.get(k).and_then(Value::as_array))
            .flatten()
            .collect();
        let Some(session) = records
            .first()
            .and_then(|r| r.get(2))
            .and_then(Value::as_u64)
            .and_then(|i| sessions.get(i as usize))
            .and_then(Value::as_str)
        else {
            continue;
        };
        let session_id = if is_claude_subagent_path(log) {
            let stem = log.file_stem().unwrap_or_default().to_string_lossy();
            format!("claude:{session}:subagent:{stem}")
        } else {
            format!("claude:{session}")
        };
        // Indexed before the log was deleted: that copy has the conversation.
        // Keep it, and only correct usage that an older reader counted wrongly.
        let known = conn
            .query_row(
                "SELECT (SELECT parser_version FROM file_index f WHERE f.file_path = s.file_path)
                 FROM sessions s WHERE s.id = ?1",
                params![session_id],
                |r| r.get::<_, Option<i64>>(0),
            )
            .optional()?;
        let outdated = matches!(known, Some(Some(v)) if v < source_parser_version("claude_code"));
        if known.is_some() && !outdated {
            continue;
        }
        let responses: Vec<Response> = records
            .iter()
            .filter_map(|r| parse_response(r, models))
            .collect();
        let keys: Vec<String> = responses
            .iter()
            .map(|r| format!("pair:{}", r.key))
            .collect();
        let key_refs: Vec<Option<&str>> = keys.iter().map(|k| Some(k.as_str())).collect();
        let counted_elsewhere = claim_responses(conn, &session_id, &key_refs)?;

        let responses: Vec<&Response> = responses
            .iter()
            .zip(&counted_elsewhere)
            .filter(|(_, elsewhere)| !**elsewhere)
            .map(|(response, _)| response)
            .collect();
        if outdated {
            replace_usage(conn, &session_id, &responses)?;
            continue;
        }

        let mut events = Vec::new();
        for response in responses {
            let mut event = ParsedEvent::new(events.len() as i64 + 1, "assistant", "message", NOTE);
            event.timestamp = response.timestamp();
            event.model = Some(response.model.clone());
            event.input_tokens = response.input;
            event.output_tokens = response.output;
            event.cache_read_tokens = response.cache_read;
            event.cache_write_tokens = response.cache_write;
            event.cache_write_1h_tokens = response.cache_write_1h;
            event.reported_cost_usd = response.reported_cost;
            event.speed = response.fast.then(|| "fast".to_string());
            events.push(event);
        }
        if events.is_empty() {
            continue;
        }
        let folder = log
            .strip_prefix(root)
            .ok()
            .and_then(|p| p.components().next())
            .map(|c| c.as_os_str().to_string_lossy().to_string())
            .unwrap_or_default();
        let mut parsed = ParsedSession::new(session_id, "claude_code");
        parsed.title = Some("Deleted session (usage only)".to_string());
        parsed.cwd = projects.get(&folder).cloned();
        parsed.project_missing_reason = Some("usage_only_log");
        parsed.file_path = Some(path.clone());
        parsed.events = events;
        persist_parsed_session(conn, parsed, summary)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::memory_db;

    #[test]
    fn restores_only_sessions_whose_log_is_gone() {
        let home = std::env::temp_dir().join(format!("palinex_recover_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let root = home.join(".claude").join("projects");
        let folder = root.join("-work-demo");
        let data = home.join(".t3").join("userdata");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(folder.join("alive.jsonl"), "").unwrap();
        std::fs::write(
            home.join(".claude.json"),
            r#"{"projects":{"/work/demo":{}}}"#,
        )
        .unwrap();
        let record = |session: i64, key: &str| {
            serde_json::json!([
                1_794_719_371_103i64,
                0,
                session,
                10,
                20,
                30,
                40,
                0,
                key,
                null,
                0,
                null,
                null,
                30
            ])
        };
        let cache = serde_json::json!({
            "models": ["claude-opus-5-5"],
            "sessions": ["alive", "gone"],
            "files": {
                folder.join("alive.jsonl").to_string_lossy(): {"p": "claude", "r": [record(0, "m0:r0")], "t": []},
                folder.join("gone.jsonl").to_string_lossy(): {"p": "claude", "r": [record(1, "m1:r1")], "t": []},
            }
        });
        std::fs::write(data.join("usage-scan-cache-v18.json"), cache.to_string()).unwrap();

        let mut conn = memory_db();
        for _ in 0..2 {
            index_recovered_usage(&mut conn, &root, &mut ScanSummary::default()).unwrap();
        }
        let rows: Vec<(String, i64, f64)> = conn
            .prepare("SELECT session_id, output_tokens, estimated_cost_usd FROM model_usage")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        // The same session, as an older reader left it: usage counted twice.
        conn.execute_batch(&format!(
            "UPDATE model_usage SET output_tokens = 80;
             UPDATE events SET output_tokens = 80, content = 'kept';
             INSERT INTO file_index (file_path, source_name, parser_version, updated_at)
             VALUES ('{}', 'claude_code', 4, 'x');",
            folder.join("gone.jsonl").to_string_lossy()
        ))
        .unwrap();
        for _ in 0..2 {
            index_recovered_usage(&mut conn, &root, &mut ScanSummary::default()).unwrap();
        }
        let repaired: (i64, i64, i64, String) = conn
            .query_row(
                "SELECT (SELECT SUM(output_tokens) FROM model_usage), output_tokens,
                        (SELECT output_tokens FROM sessions), content FROM events",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(repaired, (40, 40, 40, "kept".to_string()));

        let _ = std::fs::remove_dir_all(&home);
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].0.as_str(), rows[0].1), ("claude:gone", 40));
        // 10 x $4 + 40 x $20 + 20 x $0.20 + 30 x $8 (1-hour write), per million.
        assert!((rows[0].2 - 1084.0 / 1e6).abs() < 1e-12, "{}", rows[0].2);
    }
}
