use anyhow::{Context, Result};
use directories::ProjectDirs;
use rusqlite::{Connection, OpenFlags};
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
const CONTEXT_AB_MIGRATION: &str = include_str!("../migrations/009_context_ab.sql");
const EXECUTABLE_BENCHMARKS_MIGRATION: &str =
    include_str!("../migrations/010_executable_benchmarks.sql");
const PERF_INDEXES_MIGRATION: &str = include_str!("../migrations/011_perf_indexes.sql");
const PROJECT_MEMORY_MIGRATION: &str = include_str!("../migrations/012_project_memory.sql");
const REMEDIATION_MIGRATION: &str = include_str!("../migrations/013_remediation.sql");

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
        apply_connection_pragmas(&conn, false)?;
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
        ensure_environment_execution_columns(&conn)?;
        normalize_legacy_epoch_timestamps(&conn)?;

        Ok(Self {
            path: path.to_path_buf(),
            conn: Arc::new(Mutex::new(conn)),
        })
    }

    /// Open a concurrent read-only WAL connection for heavy analytics queries
    /// so long reads never block writes or other UI endpoints.
    pub fn read_conn(&self) -> Result<Connection> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&self.path, flags).with_context(|| {
            format!("failed to open read-only sqlite db {}", self.path.display())
        })?;
        apply_connection_pragmas(&conn, true)?;
        Ok(conn)
    }

    /// Open a dedicated read-write WAL connection for endpoints that run heavy
    /// analytics queries and persist cache rows (e.g. insights and
    /// opportunities). Falls back to the shared connection in callers for
    /// non-file databases such as `:memory:` test databases.
    pub fn concurrent_rw_conn(&self) -> Result<Connection> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(&self.path, flags).with_context(|| {
            format!(
                "failed to open read-write sqlite db {}",
                self.path.display()
            )
        })?;
        apply_connection_pragmas(&conn, false)?;
        Ok(conn)
    }
}

fn apply_connection_pragmas(conn: &Connection, read_only: bool) -> Result<()> {
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    if !read_only {
        let _ = conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;");
    }
    let _ = conn.execute_batch(
        "PRAGMA cache_size = -64000;
         PRAGMA temp_store = MEMORY;
         PRAGMA mmap_size = 268435456;",
    );
    Ok(())
}

fn apply_migrations(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS schema_migrations (
            version TEXT PRIMARY KEY,
            applied_at TEXT NOT NULL
        );",
    )
    .context("failed to create schema_migrations table")?;

    let migrations: [(&str, &str); 13] = [
        ("001_initial", INITIAL_MIGRATION),
        ("002_analytics", ANALYTICS_MIGRATION),
        ("003_analytics_indexes", ANALYTICS_INDEX_MIGRATION),
        ("004_telemetry_integrity", TELEMETRY_MIGRATION),
        ("005_semantic_intelligence", SEMANTIC_MIGRATION),
        ("006_optimizer_artifacts", OPTIMIZER_MIGRATION),
        ("007_benchmarks_arena", BENCHMARKS_MIGRATION),
        ("008_environments_lab", ENVIRONMENTS_MIGRATION),
        ("009_context_ab", CONTEXT_AB_MIGRATION),
        ("010_executable_benchmarks", EXECUTABLE_BENCHMARKS_MIGRATION),
        ("011_perf_indexes", PERF_INDEXES_MIGRATION),
        ("012_project_memory", PROJECT_MEMORY_MIGRATION),
        ("013_remediation", REMEDIATION_MIGRATION),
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

pub(crate) fn ensure_environment_execution_columns(conn: &Connection) -> Result<()> {
    ensure_column(conn, "environments", "end_commit", "TEXT")?;
    ensure_column(conn, "environments", "test_patch", "TEXT")?;
    ensure_column(conn, "environments", "code_patch", "TEXT")?;
    ensure_column(
        conn,
        "environments",
        "fail_to_pass_verified",
        "INTEGER NOT NULL DEFAULT 0",
    )?;
    ensure_column(conn, "environments", "last_verified_at", "TEXT")?;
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

/// Normalize legacy numeric Unix-epoch strings (e.g. "1780570734", "1780570734.7606187", or ms epochs) into ISO-8601 UTC.
fn normalize_legacy_epoch_timestamps(conn: &Connection) -> Result<()> {
    let epoch_expr = |col: &str| {
        format!(
            "CASE
                WHEN CAST({col} AS REAL) >= 1000000000000.0 THEN strftime('%Y-%m-%dT%H:%M:%SZ', CAST(CAST({col} AS REAL) / 1000.0 AS INTEGER), 'unixepoch')
                ELSE strftime('%Y-%m-%dT%H:%M:%SZ', CAST(CAST({col} AS REAL) AS INTEGER), 'unixepoch')
             END"
        )
    };
    let is_epoch = |col: &str| {
        format!(
            "{col} GLOB '[0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]*' AND {col} NOT GLOB '*[^0-9.]*' AND {col} NOT GLOB '*.*.*'"
        )
    };

    conn.execute_batch(&format!(
        "UPDATE sessions SET started_at = {} WHERE {};
         UPDATE sessions SET ended_at = {} WHERE {};
         UPDATE events SET timestamp = {} WHERE {};
         UPDATE tool_calls SET timestamp = {} WHERE {};
         UPDATE OR IGNORE model_usage
            SET day = CASE
                WHEN CAST(day AS REAL) >= 1000000000000.0 THEN strftime('%Y-%m-%d', CAST(CAST(day AS REAL) / 1000.0 AS INTEGER), 'unixepoch')
                ELSE strftime('%Y-%m-%d', CAST(CAST(day AS REAL) AS INTEGER), 'unixepoch')
            END
          WHERE {};
         DELETE FROM model_usage WHERE {};",
        epoch_expr("started_at"),
        is_epoch("started_at"),
        epoch_expr("ended_at"),
        is_epoch("ended_at"),
        epoch_expr("timestamp"),
        is_epoch("timestamp"),
        epoch_expr("timestamp"),
        is_epoch("timestamp"),
        is_epoch("day"),
        is_epoch("day"),
    ))
    .context("failed to normalize legacy epoch timestamps")?;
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
            let env_cols = crate::adapters::table_columns(&conn, "environments").unwrap();
            for col in [
                "end_commit",
                "test_patch",
                "code_patch",
                "fail_to_pass_verified",
                "last_verified_at",
            ] {
                assert!(
                    env_cols.iter().any(|c| c == col),
                    "missing environments.{col}"
                );
            }
            assert!(crate::adapters::table_exists(&conn, "environment_verifications").unwrap());
            assert!(crate::adapters::table_exists(&conn, "benchmark_task_audits").unwrap());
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
            assert_eq!(applied, 13);
            assert!(crate::adapters::table_exists(&conn, "project_memory").unwrap());
            assert!(crate::adapters::table_exists(&conn, "project_memory_evidence").unwrap());
            assert!(crate::adapters::table_exists(&conn, "project_memory_watermarks").unwrap());
            assert!(crate::adapters::table_exists(&conn, "remediation_recommendations").unwrap());
            let plan: Vec<String> = conn
                .prepare(
                    "EXPLAIN QUERY PLAN SELECT session_id, SUM(CASE WHEN event_type = 'tool_use' THEN 1 ELSE 0 END), SUM(CASE WHEN is_error != 0 THEN 1 ELSE 0 END) FROM events GROUP BY session_id",
                )
                .unwrap()
                .query_map([], |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert!(
                plan.iter()
                    .any(|p| p.contains("idx_events_session_type_error")),
                "expected covering index idx_events_session_type_error, got {:?}",
                plan
            );
            let ts_plan: Vec<String> = conn
                .prepare(
                    "EXPLAIN QUERY PLAN SELECT MIN(timestamp), MAX(timestamp) FROM events WHERE timestamp IS NOT NULL AND timestamp != ''",
                )
                .unwrap()
                .query_map([], |r| r.get::<_, String>(3))
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert!(
                ts_plan.iter().any(|p| p.contains("idx_events_timestamp")),
                "expected index idx_events_timestamp, got {:?}",
                ts_plan
            );
            let rconn = db.read_conn().unwrap();
            let rcount: i64 = rconn
                .query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))
                .unwrap();
            assert_eq!(rcount, 1);
        }
        {
            let db = Database::open(&path).unwrap();
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO sessions (id, source_name, title, started_at, ended_at) VALUES ('hermes:epoch','hermes','Epoch test','1780570734.7606187','1780570800')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO model_usage (session_id, model, day, input_tokens, output_tokens, turns, estimated_cost_usd) VALUES ('hermes:epoch','gpt-5','1780570734',10,5,1,0.0)",
                [],
            )
            .unwrap();
        }
        {
            let db = Database::open(&path).unwrap();
            let conn = db.conn.lock().unwrap();
            let started: String = conn
                .query_row(
                    "SELECT started_at FROM sessions WHERE id = 'hermes:epoch'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert!(started.ends_with('Z') && started.contains('T'));
            let day: String = conn
                .query_row(
                    "SELECT day FROM model_usage WHERE session_id = 'hermes:epoch'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            assert_eq!(day.len(), 10);
            assert!(day.contains('-'));
        }
        let _ = std::fs::remove_file(&path);
    }
}
