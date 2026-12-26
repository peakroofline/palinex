//! Switching a coding agent ("source") off, and removing what was indexed
//! from it.
//!
//! About 150 queries read sessions, events and usage. Instead of adding a
//! condition to each one, a connection gets temporary views with the same
//! names as the tables. SQLite resolves a temporary object first, so every
//! query on that connection sees only the sources that are switched on. The
//! stored rows do not change, so switching a source on restores it at once.

use std::sync::Arc;

use anyhow::{bail, Result};
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, post};
use axum::{Json, Router};
use rusqlite::{params, Connection};
use serde::Deserialize;
use serde_json::json;

use crate::database::Database;
use crate::server::AppState;

/// Tables that hold rows per session and are only written by a scan.
const SESSION_TABLES: &[&str] = &["events", "model_usage", "tool_calls"];

fn disabled_sources(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare("SELECT name FROM main.sources WHERE enabled = 0")?;
    let names = stmt
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(names)
}

/// Remove the filter, so the connection can write to the tables again.
pub fn clear_filter(conn: &Connection) -> Result<()> {
    for table in ["sessions", "tasks"].iter().chain(SESSION_TABLES) {
        conn.execute_batch(&format!("DROP VIEW IF EXISTS temp.{table}"))?;
    }
    Ok(())
}

/// Hide switched-off sources from every query on this connection. `tasks` is
/// hidden only when the connection never writes tasks.
pub fn apply_filter(conn: &Connection, include_tasks: bool) -> Result<()> {
    clear_filter(conn)?;
    if disabled_sources(conn)?.is_empty() {
        return Ok(());
    }
    let off = "(SELECT name FROM main.sources WHERE enabled = 0)";
    conn.execute_batch(&format!(
        "CREATE TEMP VIEW sessions AS
         SELECT * FROM main.sessions WHERE source_name NOT IN {off}"
    ))?;
    let hidden_session = |column: &str, table: &str| {
        format!(
            "EXISTS (SELECT 1 FROM main.sessions hs
                     WHERE hs.id = {table}.{column} AND hs.source_name IN {off})"
        )
    };
    for table in SESSION_TABLES {
        conn.execute_batch(&format!(
            "CREATE TEMP VIEW {table} AS SELECT * FROM main.{table} AS base WHERE NOT {}",
            hidden_session("session_id", "base")
        ))?;
    }
    if include_tasks {
        conn.execute_batch(&format!(
            "CREATE TEMP VIEW tasks AS SELECT * FROM main.tasks AS base WHERE NOT {}",
            hidden_session("session_id", "base")
        ))?;
    }
    Ok(())
}

/// Whether this connection currently hides a source.
pub fn filter_active(conn: &Connection) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_temp_master WHERE type = 'view' AND name = 'sessions'",
        [],
        |_| Ok(()),
    )
    .is_ok()
}

/// SQL condition that keeps project memory backed by at least one visible
/// session. `alias` is the project_memory table alias.
pub fn visible_memory_condition(conn: &Connection, alias: &str) -> String {
    if !filter_active(conn) {
        return "1 = 1".to_string();
    }
    format!(
        "EXISTS (SELECT 1 FROM project_memory_evidence pe
                 JOIN sessions vs ON vs.id = pe.session_id
                 WHERE pe.memory_id = {alias}.id)"
    )
}

fn require_source(conn: &Connection, name: &str) -> Result<bool> {
    match conn.query_row(
        "SELECT enabled FROM main.sources WHERE name = ?1",
        [name],
        |r| r.get::<_, i64>(0),
    ) {
        Ok(enabled) => Ok(enabled != 0),
        Err(rusqlite::Error::QueryReturnedNoRows) => bail!("Unknown source '{name}'."),
        Err(err) => Err(err.into()),
    }
}

/// Drop everything derived from the visible data, so it is computed again.
/// Dismissed recommendations are a user decision and stay.
pub fn forget_derived(conn: &Connection) -> Result<()> {
    crate::insights::invalidate_cache(conn)?;
    conn.execute_batch(
        "DELETE FROM prepared_facts WHERE key LIKE '%:%';
         DELETE FROM remediation_recommendations WHERE state != 'dismissed';",
    )?;
    Ok(())
}

pub fn set_enabled(conn: &Connection, name: &str, enabled: bool) -> Result<()> {
    require_source(conn, name)?;
    conn.execute(
        "UPDATE main.sources SET enabled = ?2 WHERE name = ?1",
        params![name, enabled as i64],
    )?;
    forget_derived(conn)
}

/// Delete the sessions that match `condition` and every row that belongs to
/// them. Returns the number of sessions.
pub fn delete_sessions(
    conn: &Connection,
    condition: &str,
    args: &[&dyn rusqlite::ToSql],
) -> Result<usize> {
    // Any table with a session_id column holds data from sessions.
    let tables: Vec<String> = {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT m.name FROM main.sqlite_master m, pragma_table_info(m.name) c
             WHERE m.type = 'table' AND c.name = 'session_id'
               AND m.name NOT LIKE 'events_fts%'",
        )?;
        let names = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        names
    };
    // `tasks` is one of them. An environment outlives its task: unlink it, or
    // the foreign key stops the whole removal.
    conn.execute(
        &format!(
            "UPDATE main.environments SET task_id = NULL WHERE task_id IN (
               SELECT id FROM main.tasks WHERE session_id IN (
                 SELECT id FROM main.sessions WHERE {condition}))"
        ),
        args,
    )?;
    for table in &tables {
        conn.execute(
            &format!(
                "DELETE FROM main.\"{table}\"
                 WHERE session_id IN (SELECT id FROM main.sessions WHERE {condition})"
            ),
            args,
        )?;
    }
    conn.execute(
        "DELETE FROM project_memory
         WHERE id NOT IN (SELECT memory_id FROM project_memory_evidence)
           AND user_confirmation_state != 'confirmed'",
        [],
    )?;
    Ok(conn.execute(
        &format!("DELETE FROM main.sessions WHERE {condition}"),
        args,
    )?)
}

/// Delete everything indexed from one source and return the number of
/// sessions removed. Only Palinex's own database changes; the agent's log
/// files are never touched. The source must be off, or the next scan would
/// bring the data back.
pub fn remove_data(conn: &mut Connection, name: &str) -> Result<usize> {
    if require_source(conn, name)? {
        bail!("Switch '{name}' off before you remove its data.");
    }
    clear_filter(conn)?;
    let tx = conn.transaction()?;
    let removed = delete_sessions(&tx, "source_name = ?1", &[&name])?;
    // Without this, a later scan would skip the files as unchanged.
    tx.execute("DELETE FROM file_index WHERE source_name = ?1", [name])?;
    if name == "antigravity" {
        tx.execute("DELETE FROM usage_cache", [])?;
    }
    tx.commit()?;
    forget_derived(conn)?;
    Ok(removed)
}

/// Run a change on an unfiltered connection, then refresh the shared one.
fn change<T>(db: &Database, work: impl FnOnce(&mut Connection) -> Result<T>) -> Result<T> {
    let mut shared = db.conn.lock().unwrap();
    clear_filter(&shared)?;
    let result = work(&mut shared);
    apply_filter(&shared, false)?;
    result
}

#[derive(Deserialize)]
struct EnabledBody {
    enabled: bool,
}

pub fn reply<T: serde::Serialize>(result: Result<T>) -> Response {
    match result {
        Ok(value) => Json(value).into_response(),
        Err(err) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

pub async fn run_change<T, F>(state: Arc<AppState>, work: F) -> Response
where
    T: serde::Serialize + Send + 'static,
    F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
{
    if state.scan_status.lock().unwrap().scanning {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "error": "Wait for the current scan to finish." })),
        )
            .into_response();
    }
    reply(state.writer.run(move |db| change(db, work)).await)
}

async fn api_set_enabled(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    Json(body): Json<EnabledBody>,
) -> Response {
    run_change(state, move |conn| {
        set_enabled(conn, &name, body.enabled)?;
        Ok(json!({ "name": name, "enabled": body.enabled }))
    })
    .await
}

async fn api_remove_data(State(state): State<Arc<AppState>>, Path(name): Path<String>) -> Response {
    run_change(state, move |conn| {
        let removed = remove_data(conn, &name)?;
        Ok(json!({ "name": name, "sessions_removed": removed }))
    })
    .await
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/sources/{name}/enabled", post(api_set_enabled))
        .route("/api/sources/{name}/data", delete(api_remove_data))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seeded() -> (Database, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!(
            "palinex_sources_{}_{:?}.db",
            std::process::id(),
            std::thread::current().id()
        ));
        let db = Database::open(&path).unwrap();
        db.conn
            .lock()
            .unwrap()
            .execute_batch(
                "INSERT INTO sources (name, root_path, detected) VALUES ('cursor','/c',1),('pi','/p',1);
                 INSERT INTO sessions (id, source_name, title) VALUES ('c1','cursor','C'),('p1','pi','P');
                 INSERT INTO events (session_id, seq, role, event_type, content)
                   VALUES ('c1',1,'user','message','alpha'),('p1',1,'user','message','beta');
                 INSERT INTO model_usage (session_id, model, day, input_tokens)
                   VALUES ('c1','m','2026-01-01',10),('p1','m','2026-01-01',5);
                 INSERT INTO tasks (title, objective, session_id, created_at, updated_at)
                   VALUES ('t','o','c1','x','x');
                 INSERT INTO environments (task_id, name, created_at) SELECT id, 'e', 'x' FROM tasks;
                 INSERT INTO file_index (file_path, source_name, updated_at)
                   VALUES ('a','cursor','x'),('b','pi','x');",
            )
            .unwrap();
        (db, path)
    }

    fn counts(conn: &Connection) -> (i64, i64, i64) {
        let one = |sql: &str| conn.query_row(sql, [], |r| r.get(0)).unwrap();
        (
            one("SELECT COUNT(*) FROM sessions"),
            one("SELECT COUNT(*) FROM events e JOIN sessions s ON s.id = e.session_id"),
            one("SELECT SUM(input_tokens) FROM model_usage"),
        )
    }

    #[test]
    fn off_hides_on_restores_and_remove_deletes() {
        let (db, path) = seeded();
        change(&db, |c| set_enabled(c, "cursor", false)).unwrap();
        assert_eq!(counts(&db.conn.lock().unwrap()), (1, 1, 5));
        assert_eq!(counts(&db.read_conn().unwrap()), (1, 1, 5));

        change(&db, |c| set_enabled(c, "cursor", true)).unwrap();
        assert_eq!(counts(&db.conn.lock().unwrap()), (2, 2, 15));

        // Data of an active source would return on the next scan.
        assert!(change(&db, |c| remove_data(c, "cursor")).is_err());
        change(&db, |c| set_enabled(c, "cursor", false)).unwrap();
        assert_eq!(change(&db, |c| remove_data(c, "cursor")).unwrap(), 1);
        change(&db, |c| set_enabled(c, "cursor", true)).unwrap();
        {
            let conn = db.conn.lock().unwrap();
            assert_eq!(counts(&conn), (1, 1, 5));
            let files: i64 = conn
                .query_row("SELECT COUNT(*) FROM file_index", [], |r| r.get(0))
                .unwrap();
            assert_eq!(files, 1);
        }
        assert!(change(&db, |c| set_enabled(c, "nope", false)).is_err());
        drop(db);
        for ext in ["db", "db-wal", "db-shm"] {
            let _ = std::fs::remove_file(path.with_extension(ext));
        }
    }
}
