//! Fingerprinted cache for project facts that are expensive to derive.
//!
//! Deriving project intelligence reads every event of a project. The result
//! changes only when a scan adds evidence, so it is stored as JSON together
//! with a fingerprint of its inputs and reused until that fingerprint moves.
//! Cache failures never fail a read: the value is derived again instead.

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{de::DeserializeOwned, Serialize};

/// Raise this when the rules that derive facts change. Otherwise a stored
/// result from before the change stays until the next new session.
const RULES: u32 = 2;

/// Cheap summary of the indexed evidence of a project. `scope` is a SQL
/// condition on the alias `s` with the project id bound to `?1`.
pub fn evidence_fingerprint(conn: &Connection, project_id: i64, scope: &str) -> Result<String> {
    let sql = format!(
        "SELECT COUNT(*), COALESCE(MAX(s.ended_at),''),
                COALESCE(SUM((SELECT COUNT(*) FROM events e WHERE e.session_id = s.id)),0),
                COALESCE(MAX((SELECT MAX(e.id) FROM events e WHERE e.session_id = s.id)),0),
                COALESCE(SUM(s.input_tokens + s.output_tokens),0)
         FROM sessions s WHERE {scope}"
    );
    let (sessions, ended, events, max_event, tokens): (i64, String, i64, i64, i64) = conn
        .query_row(&sql, params![project_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?;
    Ok(format!(
        "{}/{RULES}|{sessions}|{ended}|{events}|{max_event}|{tokens}",
        env!("CARGO_PKG_VERSION")
    ))
}

pub fn get_or_build<T, F>(conn: &Connection, key: &str, fingerprint: &str, build: F) -> Result<T>
where
    T: Serialize + DeserializeOwned,
    F: FnOnce() -> Result<T>,
{
    let cached: Option<String> = conn
        .query_row(
            "SELECT payload FROM prepared_facts WHERE key = ?1 AND fingerprint = ?2",
            params![key, fingerprint],
            |r| r.get(0),
        )
        .optional()
        .unwrap_or(None);
    if let Some(value) = cached.and_then(|json| serde_json::from_str(&json).ok()) {
        return Ok(value);
    }
    let value = build()?;
    if let Ok(json) = serde_json::to_string(&value) {
        let _ = conn.execute(
            "INSERT INTO prepared_facts (key, fingerprint, payload) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET fingerprint = ?2, payload = ?3",
            params![key, fingerprint, json],
        );
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuses_until_the_fingerprint_changes() {
        let conn = Connection::open_in_memory().unwrap();
        // Without the table the value is still built.
        assert_eq!(get_or_build(&conn, "k", "a", || Ok(1)).unwrap(), 1);
        conn.execute_batch(include_str!("../migrations/014_prepared_facts.sql"))
            .unwrap();
        assert_eq!(get_or_build(&conn, "k", "a", || Ok(2)).unwrap(), 2);
        assert_eq!(get_or_build(&conn, "k", "a", || Ok(3)).unwrap(), 2);
        assert_eq!(get_or_build(&conn, "k", "b", || Ok(4)).unwrap(), 4);
    }
}
