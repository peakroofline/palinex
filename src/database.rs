use anyhow::{Context, Result};
use directories::ProjectDirs;
use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

const INITIAL_MIGRATION: &str = include_str!("../migrations/001_initial.sql");
const ANALYTICS_MIGRATION: &str = include_str!("../migrations/002_analytics.sql");
const ANALYTICS_INDEX_MIGRATION: &str = include_str!("../migrations/003_analytics_indexes.sql");
const TELEMETRY_MIGRATION: &str = include_str!("../migrations/004_telemetry_integrity.sql");
const SEMANTIC_MIGRATION: &str = include_str!("../migrations/005_semantic_intelligence.sql");
const OPTIMIZER_MIGRATION: &str = include_str!("../migrations/006_optimizer_artifacts.sql");
const BENCHMARKS_MIGRATION: &str = include_str!("../migrations/007_benchmarks_arena.sql");
const ENVIRONMENTS_MIGRATION: &str = include_str!("../migrations/008_environments_lab.sql");

#[derive(Clone)]
pub struct Database {
    pub path: PathBuf,
    pub conn: Arc<Mutex<Connection>>,
}

impl Database {
    pub fn open_default() -> Result<Self> {
        let path = default_db_path()?;
        Self::open(&path)
    }

    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("failed to create db directory {}", parent.display()))?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("failed to open sqlite db {}", path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        apply_migrations(&conn)?;
        ensure_column(&conn, "sessions", "project_provenance", "TEXT")?;
        ensure_column(
            &conn,
            "sessions",
            "project_confidence",
            "REAL NOT NULL DEFAULT 0.0",
        )?;
        ensure_column(&conn, "model_usage", "pricing_source", "TEXT")?;
        ensure_column(&conn, "model_usage", "pricing_version", "TEXT")?;
        ensure_column(&conn, "model_usage", "pricing_status", "TEXT")?;
        ensure_column(
            &conn,
            "model_usage",
            "pricing_coverage",
            "REAL NOT NULL DEFAULT 1.0",
        )?;

        Ok(Self {
            path: path.to_path_buf(),
            conn: Arc::new(Mutex::new(conn)),
        })
    }
}

fn apply_migrations(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version TEXT PRIMARY KEY,
            applied_at TEXT NOT NULL
        );",
    )
    .context("failed to create schema_migrations table")?;

    let migrations: [(&str, &str); 8] = [
        ("001_initial", INITIAL_MIGRATION),
        ("002_analytics", ANALYTICS_MIGRATION),
        ("003_analytics_indexes", ANALYTICS_INDEX_MIGRATION),
        ("004_telemetry_integrity", TELEMETRY_MIGRATION),
        ("005_semantic_intelligence", SEMANTIC_MIGRATION),
        ("006_optimizer_artifacts", OPTIMIZER_MIGRATION),
        ("007_benchmarks_arena", BENCHMARKS_MIGRATION),
        ("008_environments_lab", ENVIRONMENTS_MIGRATION),
    ];
    for (version, sql) in migrations {
        let applied: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM schema_migrations WHERE version = ?1",
                [version],
                |r| r.get(0),
            )
            .ok();
        if applied.is_some() {
            continue;
        }
        conn.execute_batch(sql)
            .with_context(|| format!("failed to apply SQLite migration {version}"))?;
        conn.execute(
            "INSERT OR IGNORE INTO schema_migrations (version, applied_at) VALUES (?1, ?2)",
            rusqlite::params![version, chrono::Utc::now().to_rfc3339()],
        )?;
    }
    Ok(())
}

fn ensure_column(conn: &Connection, table: &str, column: &str, ddl: &str) -> Result<()> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info(\"{}\")", table))?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !cols.iter().any(|c| c == column) {
        conn.execute_batch(&format!(
            "ALTER TABLE \"{}\" ADD COLUMN \"{}\" {}",
            table, column, ddl
        ))
        .with_context(|| format!("failed to add column {table}.{column}"))?;
    }
    Ok(())
}

pub fn default_db_path() -> Result<PathBuf> {
    if let Ok(custom) = std::env::var("PALINEX_DB_PATH") {
        if !custom.trim().is_empty() {
            return Ok(PathBuf::from(custom));
        }
    }
    let proj = ProjectDirs::from("dev", "palinex", "palinex")
        .context("could not resolve platform app data directory")?;
    Ok(proj.data_local_dir().join("palinex.db"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migrations_are_idempotent_and_preserve_existing_data() {
        let path =
            std::env::temp_dir().join(format!("palinex_migration_test_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("db-wal"));
        let _ = std::fs::remove_file(path.with_extension("db-shm"));
        {
            let db = Database::open(&path).unwrap();
            let conn = db.conn.lock().unwrap();
            conn.execute("INSERT INTO projects (name, root_path, created_at, updated_at) VALUES ('synthetic','/tmp/synthetic','2026-01-01','2026-01-01')", []).unwrap();
            let cols = crate::adapters::table_columns(&conn, "sessions").unwrap();
            assert!(cols.iter().any(|c| c == "project_provenance"));
            assert!(cols.iter().any(|c| c == "project_confidence"));
        }
        {
            let db = Database::open(&path).unwrap();
            let conn = db.conn.lock().unwrap();
            let count: i64 = conn
                .query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 1);
            let applied: i64 = conn
                .query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))
                .unwrap();
            assert_eq!(applied, 8);
        }
        let _ = std::fs::remove_file(&path);
    }
}
