//! Removing a project from the index, and restoring it.
//!
//! Removal deletes what Palinex indexed about a project and keeps later scans
//! from adding it again. It never touches the project folder or the agents'
//! own log files.

use std::path::Path;
use std::sync::Arc;

use anyhow::{bail, Result};
use axum::extract::{Path as UrlPath, State};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::discovery::{canonical_path_key, normalize_project_root};
use crate::server::AppState;
use crate::sources::{delete_sessions, forget_derived, reply, run_change};

#[derive(Debug, Serialize)]
pub struct RemovedProject {
    pub root_key: String,
    pub name: String,
    pub root_path: String,
    pub removed_at: String,
}

fn key_for(path: &str) -> String {
    let root = normalize_project_root(Path::new(path));
    canonical_path_key(&root.to_string_lossy()).0
}

/// True when a session in `cwd` belongs to a removed project. Remembers its
/// log file, so restoring the project also finds sessions recorded since.
pub fn skip_session(conn: &Connection, cwd: &str, file_path: Option<&str>) -> Result<bool> {
    // Agents that Palinex itself started for a test are not work of the user.
    if cwd.contains(crate::benchmarks::harness::WORK_FOLDER) {
        return Ok(true);
    }
    let any = conn
        .query_row("SELECT 1 FROM removed_projects LIMIT 1", [], |_| Ok(()))
        .optional()
        // Databases built by tests may lack the table.
        .unwrap_or(None);
    if any.is_none() {
        return Ok(false);
    }
    let key = key_for(cwd);
    let removed = conn
        .query_row(
            "SELECT 1 FROM removed_projects WHERE root_key = ?1",
            [&key],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if removed {
        if let Some(file) = file_path {
            conn.execute(
                "INSERT OR IGNORE INTO removed_project_files (root_key, file_path) VALUES (?1, ?2)",
                params![key, file],
            )?;
        }
    }
    Ok(removed)
}

pub fn remove(conn: &mut Connection, project_id: i64) -> Result<(String, usize)> {
    let canonical: i64 = conn
        .query_row(
            "SELECT canonical_project_id FROM project_identity WHERE project_id = ?1",
            [project_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or(project_id);
    // Worktrees and renamed paths of one project are removed together.
    let members: Vec<(i64, String, String)> = {
        let mut stmt = conn.prepare(
            "SELECT p.id, p.name, p.root_path FROM projects p
             LEFT JOIN project_identity pi ON pi.project_id = p.id
             WHERE p.id = ?1 OR pi.canonical_project_id = ?1",
        )?;
        let rows = stmt
            .query_map([canonical], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        rows
    };
    let Some(name) = members
        .iter()
        .find(|(id, _, _)| *id == canonical)
        .map(|(_, name, _)| name.clone())
    else {
        bail!("This project is not in the index.");
    };
    let now = chrono::Utc::now().to_rfc3339();
    let tx = conn.transaction()?;
    let mut sessions = 0;
    for (id, member_name, root) in &members {
        let key = key_for(root);
        tx.execute(
            "INSERT OR IGNORE INTO removed_projects (root_key, name, root_path, removed_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![key, member_name, root, now],
        )?;
        tx.execute(
            "INSERT OR IGNORE INTO removed_project_files (root_key, file_path)
             SELECT ?1, file_path FROM sessions WHERE project_id = ?2 AND file_path IS NOT NULL",
            params![key, id],
        )?;
        sessions += delete_sessions(&tx, "project_id = ?1", &[id])?;
    }
    // Cached findings refer to projects, so they go before the project rows.
    forget_derived(&tx)?;
    for (id, _, _) in &members {
        for sql in [
            "DELETE FROM project_memory WHERE canonical_project_id = ?1",
            "DELETE FROM project_memory_watermarks WHERE canonical_project_id = ?1",
            "DELETE FROM remediation_recommendations WHERE project_id = ?1",
            "DELETE FROM generated_artifacts WHERE project_id = ?1",
            // An environment kept below may still name one of these tasks.
            "UPDATE environments SET task_id = NULL
             WHERE task_id IN (SELECT id FROM tasks WHERE project_id = ?1)",
            "DELETE FROM tasks WHERE project_id = ?1",
            // Past benchmark runs may still use an environment: keep, unlink.
            "UPDATE environments SET project_id = NULL WHERE project_id = ?1",
            "UPDATE project_identity SET worktree_parent_id = NULL WHERE worktree_parent_id = ?1",
        ] {
            tx.execute(sql, [id])?;
        }
    }
    for (id, _, _) in &members {
        tx.execute("DELETE FROM projects WHERE id = ?1", [id])?;
    }
    tx.commit()?;
    Ok((name, sessions))
}

pub fn list(conn: &Connection) -> Result<Vec<RemovedProject>> {
    let mut stmt = conn.prepare(
        "SELECT root_key, name, root_path, removed_at FROM removed_projects
         ORDER BY removed_at DESC, name",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(RemovedProject {
                root_key: r.get(0)?,
                name: r.get(1)?,
                root_path: r.get(2)?,
                removed_at: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(rows)
}

/// Allow a project again. The next scan reads its log files from the start.
pub fn restore(conn: &mut Connection, root_key: &str) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute(
        // A database with many sessions also has one key for each session.
        "DELETE FROM file_index WHERE EXISTS
           (SELECT 1 FROM removed_project_files r WHERE r.root_key = ?1
             AND (file_index.file_path = r.file_path
               OR substr(file_index.file_path, 1, length(r.file_path) + 1) = r.file_path || '#'))",
        [root_key],
    )?;
    tx.execute(
        "DELETE FROM removed_project_files WHERE root_key = ?1",
        [root_key],
    )?;
    if tx.execute(
        "DELETE FROM removed_projects WHERE root_key = ?1",
        [root_key],
    )? == 0
    {
        bail!("This project is not in the removed list.");
    }
    tx.commit()?;
    Ok(())
}

async fn api_remove(State(state): State<Arc<AppState>>, UrlPath(id): UrlPath<i64>) -> Response {
    run_change(state, move |conn| {
        let (name, sessions) = remove(conn, id)?;
        Ok(json!({ "name": name, "sessions_removed": sessions }))
    })
    .await
}

async fn api_list(State(state): State<Arc<AppState>>) -> Response {
    reply(
        crate::server::run_read_only(state.db.clone(), list)
            .await
            .map_err(anyhow::Error::msg),
    )
}

#[derive(Deserialize)]
struct RestoreBody {
    root_key: String,
}

async fn api_restore(
    State(state): State<Arc<AppState>>,
    Json(body): Json<RestoreBody>,
) -> Response {
    run_change(state, move |conn| {
        restore(conn, &body.root_key)?;
        Ok(json!({ "restored": true }))
    })
    .await
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/projects/{id}/remove", post(api_remove))
        .route("/api/removed-projects", get(api_list))
        .route("/api/removed-projects/restore", post(api_restore))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removed_project_stays_out_until_restored() {
        let path = std::env::temp_dir().join(format!("palinex_removed_{}.db", std::process::id()));
        let db = crate::database::Database::open(&path).unwrap();
        let mut conn = db.concurrent_rw_conn().unwrap();
        conn.execute_batch(
            "INSERT INTO projects (id, name, root_path, created_at, updated_at)
               VALUES (1,'a','/synthetic/a','x','x'),(2,'b','/synthetic/b','x','x');
             INSERT INTO sessions (id, source_name, project_id, title, file_path)
               VALUES ('s1','pi',1,'S','/logs/1'),('s2','pi',2,'S','/logs/2');
             INSERT INTO events (session_id, seq, role, event_type, content)
               VALUES ('s1',1,'user','message','x'),('s2',1,'user','message','y');
             INSERT INTO tasks (project_id, title, objective, session_id, created_at, updated_at)
               VALUES (1,'t','o','s1','x','x');
             INSERT INTO environments (task_id, project_id, name, created_at)
               SELECT id, 1, 'e', 'x' FROM tasks;
             INSERT INTO file_index (file_path, source_name, updated_at)
               VALUES ('/logs/1','pi','x'),('/logs/2','pi','x');",
        )
        .unwrap();
        crate::discovery::recompute_project_identities(&mut conn).unwrap();
        fn count(conn: &Connection, table: &str) -> i64 {
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
                .unwrap()
        }

        assert_eq!(remove(&mut conn, 1).unwrap(), ("a".to_string(), 1));
        for table in ["sessions", "events", "projects"] {
            assert_eq!(count(&conn, table), 1, "{table}");
        }
        assert_eq!(count(&conn, "tasks"), 0);
        assert_eq!(
            count(
                &conn,
                "environments WHERE task_id IS NULL AND project_id IS NULL"
            ),
            1,
            "kept, unlinked"
        );

        // New sessions stay out, in the project and its worktrees only.
        assert!(skip_session(&conn, "/synthetic/a", Some("/logs/3")).unwrap());
        assert!(skip_session(&conn, "/synthetic/a/.claude/worktrees/x", None).unwrap());
        assert!(!skip_session(&conn, "/synthetic/b", None).unwrap());

        let removed = list(&conn).unwrap();
        assert_eq!(removed.len(), 1);
        restore(&mut conn, &removed[0].root_key).unwrap();
        assert!(!skip_session(&conn, "/synthetic/a", None).unwrap());
        assert_eq!(count(&conn, "file_index"), 1, "only its log is read again");
        assert!(remove(&mut conn, 99).is_err());
        drop(conn);
        drop(db);
        for ext in ["db", "db-wal", "db-shm"] {
            let _ = std::fs::remove_file(path.with_extension(ext));
        }
    }
}
