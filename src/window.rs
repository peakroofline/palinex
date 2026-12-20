//! The "past 24 hours" view.
//!
//! Usage is stored per calendar day, and every analysis query filters by day.
//! For a rolling window, a connection gets temporary tables with the same
//! names that hold only the window: the sessions active in it, with their
//! counts and cost recomputed from the events inside it. The day-based
//! queries then run unchanged and see nothing older.

use std::collections::{BTreeMap, HashMap};

use anyhow::Result;
use rusqlite::{params, Connection};

/// Start of the window, in the timestamp format used by events.
pub fn since() -> String {
    (chrono::Utc::now() - chrono::Duration::hours(24))
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string()
}

#[derive(Default)]
struct Usage {
    input: i64,
    output: i64,
    cache_read: i64,
    cache_write: i64,
    turns: i64,
    cost: f64,
    priced: bool,
}

/// Limit this connection to events at or after `since`. Switched-off sources
/// that are already hidden stay hidden.
pub fn apply(conn: &Connection, since: &str) -> Result<()> {
    conn.execute(
        "CREATE TEMP TABLE window_sessions AS
         SELECT * FROM sessions
         WHERE id IN (SELECT session_id FROM events WHERE timestamp >= ?1)",
        [since],
    )?;
    crate::sources::clear_filter(conn)?;
    conn.execute_batch(&format!(
        "CREATE TEMP TABLE sessions AS SELECT * FROM window_sessions;
         CREATE UNIQUE INDEX temp.window_session_id ON sessions(id);
         DROP TABLE window_sessions;
         CREATE TEMP VIEW events AS SELECT * FROM main.events AS base
           WHERE base.timestamp >= '{since}' AND base.session_id IN (SELECT id FROM temp.sessions);
         CREATE TEMP VIEW tool_calls AS SELECT * FROM main.tool_calls AS base
           WHERE base.timestamp >= '{since}' AND base.session_id IN (SELECT id FROM temp.sessions);
         CREATE TEMP VIEW tasks AS SELECT * FROM main.tasks AS base
           WHERE base.session_id IN (SELECT id FROM temp.sessions);
         CREATE TEMP TABLE model_usage AS SELECT * FROM main.model_usage WHERE 0;"
    ))?;

    let mut usage: BTreeMap<(String, String, String), Usage> = BTreeMap::new();
    let mut corrections: HashMap<String, i64> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT e.session_id, COALESCE(e.model, s.primary_model, 'unknown'),
                    substr(e.timestamp, 1, 10), e.input_tokens, e.output_tokens,
                    e.cache_read_tokens, e.cache_write_tokens,
                    CASE WHEN e.role = 'user' AND e.event_type = 'message' THEN e.content END,
                    e.cache_write_1h_tokens, e.cost_usd
             FROM events e JOIN sessions s ON s.id = e.session_id",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let session: String = r.get(0)?;
            if let Some(text) = r.get::<_, Option<String>>(7)? {
                if crate::adapters::looks_like_user_correction(&text) {
                    *corrections.entry(session.clone()).or_default() += 1;
                }
            }
            let tokens: [i64; 4] = [r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?];
            if tokens.iter().all(|t| *t == 0) {
                continue;
            }
            let raw: String = r.get(1)?;
            let model = crate::adapters::normalize_model_name(&raw).unwrap_or(raw);
            let one_hour: i64 = r.get(8)?;
            let cost = r.get::<_, Option<f64>>(9)?.or_else(|| {
                crate::rates::table().cost(&crate::rates::Usage {
                    model: &model,
                    input: tokens[0],
                    output: tokens[1],
                    cache_read: tokens[2],
                    cache_write: tokens[3],
                    cache_write_1h: one_hour,
                    ..Default::default()
                })
            });
            let total = usage.entry((session, model, r.get(2)?)).or_default();
            total.input += tokens[0];
            total.output += tokens[1];
            total.cache_read += tokens[2];
            total.cache_write += tokens[3];
            total.turns += 1;
            total.cost += cost.unwrap_or(0.0);
            total.priced |= cost.is_some();
        }
    }
    {
        let mut insert = conn.prepare(
            "INSERT INTO temp.model_usage (id, session_id, model, day, input_tokens,
                output_tokens, cache_read_tokens, cache_write_tokens, turns,
                estimated_cost_usd, pricing_status, pricing_coverage, cache_write_1h_tokens)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 1.0, 0)",
        )?;
        for (n, ((session, model, day), u)) in usage.iter().enumerate() {
            insert.execute(params![
                n as i64 + 1,
                session,
                model,
                day,
                u.input,
                u.output,
                u.cache_read,
                u.cache_write,
                u.turns,
                u.cost,
                crate::pricing::usage_status(u.priced)
            ])?;
        }
    }
    // A long session that was active in the window counts as part of it, with
    // only the work done inside the window.
    let usage_sum = |column: &str| {
        format!(
            "{column} = (SELECT COALESCE(SUM({column}), 0) FROM temp.model_usage m
                         WHERE m.session_id = sessions.id)"
        )
    };
    let columns = [
        "input_tokens",
        "output_tokens",
        "cache_read_tokens",
        "cache_write_tokens",
        "estimated_cost_usd",
    ]
    .map(usage_sum)
    .join(", ");
    conn.execute(
        &format!(
            "UPDATE temp.sessions SET {columns},
                started_at = MAX(COALESCE(started_at, ?1), ?1),
                tool_call_count = (SELECT COUNT(*) FROM tool_calls t WHERE t.session_id = sessions.id),
                error_signals = (SELECT COUNT(*) FROM events e
                                 WHERE e.session_id = sessions.id AND e.is_error = 1),
                correction_signals = 0"
        ),
        [since],
    )?;
    for (session, count) in corrections {
        conn.execute(
            "UPDATE temp.sessions SET correction_signals = ?2 WHERE id = ?1",
            params![session, count],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_only_work_inside_the_window() {
        let path = std::env::temp_dir().join(format!("palinex_window_{}.db", std::process::id()));
        let db = crate::database::Database::open(&path).unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute_batch(
                "INSERT INTO sessions (id, source_name, title, started_at, primary_model, input_tokens)
                   VALUES ('long','pi','L','2026-01-01T00:00:00Z','claude-sonnet-4',300),
                          ('old','pi','O','2026-01-01T00:00:00Z','claude-sonnet-4',50);
                 INSERT INTO events (session_id, seq, timestamp, role, event_type, content, input_tokens, is_error)
                   VALUES ('long',1,'2026-01-01T01:00:00Z','assistant','message','a',200,1),
                          ('long',2,'2026-01-03T01:00:00Z','assistant','message','b',100,0),
                          ('old',1,'2026-01-01T01:00:00Z','assistant','message','c',50,0);",
            )
            .unwrap();
        let conn = db.filtered_rw_conn().unwrap();
        apply(&conn, "2026-01-02T12:00:00").unwrap();
        let row: (i64, String, i64, i64) = conn
            .query_row(
                "SELECT COUNT(*), MAX(started_at), SUM(input_tokens), SUM(error_signals) FROM sessions",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(row, (1, "2026-01-02T12:00:00".to_string(), 100, 0));
        let sum = |sql: &str| -> i64 { conn.query_row(sql, [], |r| r.get(0)).unwrap() };
        assert_eq!(sum("SELECT SUM(input_tokens) FROM model_usage"), 100);
        // Stored data is untouched.
        assert_eq!(sum("SELECT SUM(input_tokens) FROM main.sessions"), 350);
        drop(conn);
        drop(db);
        for ext in ["db", "db-wal", "db-shm"] {
            let _ = std::fs::remove_file(path.with_extension(ext));
        }
    }
}
