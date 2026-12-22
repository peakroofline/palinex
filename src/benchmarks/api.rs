//! Axum sub-router and JSON contracts for Benchmark Studio and Live Arena.
//!
//! Integration: merge `benchmarks::api::routes()` into the application router
//! before `.with_state(state)`.

use axum::{
    body::{Body, Bytes},
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::sync::Arc;

use crate::inference::{CancellationToken, SemanticBackend};
use crate::server::{run_read_only, AppState};

use super::attribution::get_harness_attribution;
use super::builder::{
    benchmark_requires_execution_check, export_benchmark, generate_benchmark_from_session,
    generate_benchmark_nl, get_benchmark_detail, import_benchmark, list_benchmarks,
    validate_benchmark_tasks_with_options, ExportFormat,
};
use super::grounded::{audit_benchmark, list_audits, AuditRequest, BenchmarkTaskAudit};
use super::harness;
use super::leaderboard::{get_leaderboard_with_mode, LeaderboardResponse};
use super::model_advisor::{compute_advisor, sync_aa_api_v2, ModelAdvisorResponse};
use super::python_exec::{
    catalog_entries, generate_python_exec_benchmark, GeneratePythonExecRequest,
    PythonExecCatalogEntry,
};
use super::runner::{
    cancel_run, get_ab_run_detail, get_run_detail, list_ab_runs, list_runs, start_ab_run,
    start_arena_run, AbRunError, ArenaProvider, ArenaRun, ArenaRunDetail, ContextAbRunDetail,
    ContextAbRunSummary, FireworksArenaProvider, HybridArenaProvider, OpenRouterArenaProvider,
    StartArenaRequest,
};
use super::schema::{
    Benchmark, BenchmarkDetail, FromSessionRequest, GenerateNlRequest, ImportBenchmarkResponse,
    StartContextAbRequest, ValidateBenchmarkRequest, ValidateBenchmarkResponse,
};
use super::suite_builder::{
    generate_personalized_suite, ExtractedTaskRequirements, PersonalizedSuiteRequest,
    REQUIREMENT_FAMILY_DUPLICATE_DEDUP, REQUIREMENT_FAMILY_FALSY_FALLBACK_OVERRIDE,
    REQUIREMENT_FAMILY_MISSING_FIELD_SCHEMA, REQUIREMENT_FAMILY_TEMPORAL_BOUNDARY_WINDOW,
};
use super::templates::TemplateStressParams;
use crate::workload;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/benchmarks", get(api_list_benchmarks))
        .route("/api/benchmarks/model-advisor", get(api_model_advisor))
        .route(
            "/api/benchmarks/model-advisor/sync-aa",
            post(api_sync_aa_catalog),
        )
        .route("/api/benchmarks/generate-nl", post(api_generate_nl))
        .route(
            "/api/benchmarks/python-exec/catalog",
            get(api_python_exec_catalog),
        )
        .route(
            "/api/benchmarks/generate-python-exec",
            post(api_generate_python_exec),
        )
        .route(
            "/api/benchmarks/generate-personalized",
            post(api_generate_personalized),
        )
        .route("/api/benchmarks/from-session", post(api_from_session))
        .route("/api/benchmarks/import", post(api_import))
        .route("/api/benchmarks/{id}", get(api_get_benchmark))
        .route("/api/benchmarks/{id}/export", get(api_export_benchmark))
        .route(
            "/api/benchmarks/{id}/validate",
            post(api_validate_benchmark),
        )
        .route("/api/benchmarks/{id}/audit", post(api_audit_benchmark))
        .route("/api/benchmarks/{id}/audits", get(api_list_audits))
        .route(
            "/api/analytics/harness-attribution",
            get(api_harness_attribution),
        )
        .route("/api/arena/providers", get(api_arena_providers))
        .route("/api/arena/harnesses", get(api_arena_harnesses))
        .route("/api/arena/runs", get(api_list_runs).post(api_start_run))
        .route("/api/arena/runs/{id}", get(api_get_run))
        .route("/api/arena/runs/{id}/cancel", post(api_cancel_run))
        .route(
            "/api/arena/ab-runs",
            get(api_list_ab_runs).post(api_start_ab_run),
        )
        .route("/api/arena/ab-runs/{id}", get(api_get_ab_run))
        .route("/api/leaderboard", get(api_leaderboard))
}

fn err_response(status: StatusCode, message: impl Into<String>) -> Response {
    (status, Json(serde_json::json!({"error": message.into()}))).into_response()
}

async fn api_list_benchmarks(State(state): State<Arc<AppState>>) -> Response {
    let conn = state.db.conn.lock().unwrap();
    match list_benchmarks(&conn) {
        Ok(list) => (StatusCode::OK, Json::<Vec<Benchmark>>(list)).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_get_benchmark(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Response {
    let conn = state.db.conn.lock().unwrap();
    match get_benchmark_detail(&conn, id) {
        Ok(Some(detail)) => (StatusCode::OK, Json(detail)).into_response(),
        Ok(None) => err_response(StatusCode::NOT_FOUND, format!("benchmark {id} not found")),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

fn fireworks_model(state: &AppState) -> Result<String, String> {
    if !state.fireworks().semantic_ready() {
        return Err("Fireworks is not configured. Add an API key in Settings".to_string());
    }
    state
        .fireworks()
        .config
        .model_or_err()
        .map(|s| s.to_string())
        .map_err(|e| e.to_string())
}

async fn api_generate_nl(
    State(state): State<Arc<AppState>>,
    Json(req): Json<GenerateNlRequest>,
) -> Response {
    let model = match fireworks_model(&state) {
        Ok(m) => m,
        Err(e) => return err_response(StatusCode::BAD_REQUEST, e),
    };
    let backend = state.fireworks();
    match generate_benchmark_nl(
        state.db.conn.clone(),
        &backend,
        &model,
        &req,
        &CancellationToken::new(),
    )
    .await
    {
        Ok(detail) => (StatusCode::OK, Json::<BenchmarkDetail>(detail)).into_response(),
        Err(e) => err_response(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

fn benchmark_name_exists(conn: &Connection, name: &str) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM benchmarks WHERE name = ?1)",
        rusqlite::params![name],
        |row| row.get::<_, i64>(0),
    )
    .map(|value| value != 0)
}

fn split_numeric_suffix(name: &str) -> (&str, u32) {
    if let Some(open) = name.rfind(" (") {
        if name.ends_with(')') {
            let inner = &name[open + 2..name.len() - 1];
            if !inner.is_empty() && inner.chars().all(|c| c.is_ascii_digit()) {
                if let Ok(number) = inner.parse::<u32>() {
                    return (&name[..open], number);
                }
            }
        }
    }
    (name, 1)
}

/// Return `desired` unchanged when no benchmark uses that name, otherwise
/// append a clean numeric suffix (" (2)", " (3)", ...) so the Library and the
/// benchmark dropdowns never accumulate identical duplicate names.
fn unique_benchmark_name(conn: &Connection, desired: &str) -> rusqlite::Result<String> {
    let trimmed = desired.trim();
    let base = if trimmed.is_empty() {
        "Untitled benchmark"
    } else {
        trimmed
    };
    if !benchmark_name_exists(conn, base)? {
        return Ok(base.to_string());
    }
    // If the desired name already carries a numeric suffix, continue after it.
    let (stem, start) = split_numeric_suffix(base);
    let mut suffix = start.saturating_add(1).max(2);
    loop {
        let candidate = format!("{stem} ({suffix})");
        if !benchmark_name_exists(conn, &candidate)? {
            return Ok(candidate);
        }
        suffix = suffix.saturating_add(1);
    }
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        rusqlite::params![name],
        |row| row.get::<_, i64>(0),
    )
    .map(|value| value != 0)
    .unwrap_or(false)
}

fn column_exists(conn: &Connection, table: &str, column: &str) -> bool {
    let sql = format!("PRAGMA table_info({table})");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return false;
    };
    stmt.query_map([], |row| row.get::<_, String>(1))
        .map(|rows| rows.flatten().any(|name| name == column))
        .unwrap_or(false)
}

#[derive(Debug, Clone)]
struct EvidenceDocument {
    scope_key: String,
    evidence_ref: String,
    text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrictionCategory {
    DuplicateDedup,
    MissingFieldSchema,
    TemporalBoundaryWindow,
    FalsyFallbackOverride,
}

struct FrictionRule {
    pattern: &'static str,
    operation: &'static str,
    constraint: &'static str,
    edge_case: &'static str,
    friction: &'static str,
}

const DUPLICATE_RULES: &[FrictionRule] = &[
    FrictionRule {
        pattern: "dedup",
        operation: "deduplicate_records",
        constraint: "keep_first_occurrence",
        edge_case: "duplicate_key",
        friction: "deduplication",
    },
    FrictionRule {
        pattern: "duplicate",
        operation: "deduplicate_records",
        constraint: "track_duplicate_ids",
        edge_case: "duplicate_key",
        friction: "duplicate_keys",
    },
    FrictionRule {
        pattern: "idempoten",
        operation: "enforce_idempotency",
        constraint: "reject_replayed_operations",
        edge_case: "idempotent_replay",
        friction: "idempotency",
    },
    FrictionRule {
        pattern: "double count",
        operation: "avoid_double_counting",
        constraint: "count_each_record_once",
        edge_case: "double_count_guard",
        friction: "double_counting",
    },
    FrictionRule {
        pattern: "double-count",
        operation: "avoid_double_counting",
        constraint: "count_each_record_once",
        edge_case: "double_count_guard",
        friction: "double_counting",
    },
    FrictionRule {
        pattern: "unique constraint",
        operation: "respect_unique_constraints",
        constraint: "enforce_unique_key",
        edge_case: "unique_constraint_conflict",
        friction: "unique_constraint",
    },
];

const MISSING_FIELD_RULES: &[FrictionRule] = &[
    FrictionRule {
        pattern: "null",
        operation: "handle_null_values",
        constraint: "preserve_null_semantics",
        edge_case: "null_field_value",
        friction: "null_handling",
    },
    FrictionRule {
        pattern: "missing field",
        operation: "handle_missing_fields",
        constraint: "explicit_missing_field_handling",
        edge_case: "missing_model_key",
        friction: "missing_fields",
    },
    FrictionRule {
        pattern: "missing-field",
        operation: "handle_missing_fields",
        constraint: "explicit_missing_field_handling",
        edge_case: "missing_model_key",
        friction: "missing_fields",
    },
    FrictionRule {
        pattern: "missing key",
        operation: "handle_missing_keys",
        constraint: "guard_missing_keys",
        edge_case: "missing_timestamp",
        friction: "missing_keys",
    },
    FrictionRule {
        pattern: "missing-key",
        operation: "handle_missing_keys",
        constraint: "guard_missing_keys",
        edge_case: "missing_timestamp",
        friction: "missing_keys",
    },
    FrictionRule {
        pattern: "keyerror",
        operation: "handle_missing_keys",
        constraint: "catch_key_errors",
        edge_case: "missing_timestamp",
        friction: "keyerror",
    },
    FrictionRule {
        pattern: "nonetype",
        operation: "handle_none_type",
        constraint: "guard_none_values",
        edge_case: "null_field_value",
        friction: "nonetype",
    },
    FrictionRule {
        pattern: "schema parse",
        operation: "validate_schema_parse",
        constraint: "fail_on_schema_mismatch",
        edge_case: "schema_parse_error",
        friction: "schema_parse",
    },
    FrictionRule {
        pattern: "schema-parse",
        operation: "validate_schema_parse",
        constraint: "fail_on_schema_mismatch",
        edge_case: "schema_parse_error",
        friction: "schema_parse",
    },
    FrictionRule {
        pattern: "schema_parse",
        operation: "validate_schema_parse",
        constraint: "fail_on_schema_mismatch",
        edge_case: "schema_parse_error",
        friction: "schema_parse",
    },
];

const BOUNDARY_RULES: &[FrictionRule] = &[
    FrictionRule {
        pattern: "timezone",
        operation: "normalize_timezone_utc",
        constraint: "interpret_timestamps_in_utc",
        edge_case: "timezone_boundary",
        friction: "timezone",
    },
    FrictionRule {
        pattern: "utc",
        operation: "normalize_utc_time",
        constraint: "use_utc_calendar_days",
        edge_case: "timezone_boundary",
        friction: "utc",
    },
    FrictionRule {
        pattern: "midnight",
        operation: "handle_midnight_crossing",
        constraint: "split_sessions_at_midnight",
        edge_case: "session_crosses_midnight",
        friction: "midnight_crossing",
    },
    FrictionRule {
        pattern: "date range",
        operation: "apply_date_range_filter",
        constraint: "clip_to_date_range",
        edge_case: "inclusive_window_boundary",
        friction: "date_range",
    },
    FrictionRule {
        pattern: "date-range",
        operation: "apply_date_range_filter",
        constraint: "clip_to_date_range",
        edge_case: "inclusive_window_boundary",
        friction: "date_range",
    },
    FrictionRule {
        pattern: "off-by-one",
        operation: "prevent_off_by_one_errors",
        constraint: "verify_boundary_offsets",
        edge_case: "inclusive_window_boundary",
        friction: "off_by_one",
    },
    FrictionRule {
        pattern: "off by one",
        operation: "prevent_off_by_one_errors",
        constraint: "verify_boundary_offsets",
        edge_case: "inclusive_window_boundary",
        friction: "off_by_one",
    },
    FrictionRule {
        pattern: "inclusive",
        operation: "enforce_inclusive_bounds",
        constraint: "include_window_endpoints",
        edge_case: "inclusive_window_boundary",
        friction: "inclusive_bounds",
    },
    FrictionRule {
        pattern: "exclusive",
        operation: "enforce_exclusive_bounds",
        constraint: "respect_exclusive_limits",
        edge_case: "exclusive_window_boundary",
        friction: "exclusive_bounds",
    },
    FrictionRule {
        pattern: "window",
        operation: "aggregate_date_windows",
        constraint: "zero_fill_empty_windows",
        edge_case: "inclusive_window_boundary",
        friction: "window_aggregation",
    },
    FrictionRule {
        pattern: "boundary",
        operation: "handle_boundary_conditions",
        constraint: "handle_boundary_conditions",
        edge_case: "inclusive_window_boundary",
        friction: "boundary_conditions",
    },
    FrictionRule {
        pattern: "timestamp",
        operation: "parse_timestamps",
        constraint: "parse_iso_timestamps",
        edge_case: "missing_timestamp",
        friction: "timestamp_parsing",
    },
];

const FALSY_RULES: &[FrictionRule] = &[
    FrictionRule {
        pattern: "falsy",
        operation: "preserve_falsy_values",
        constraint: "preserve_falsy_overrides",
        edge_case: "empty_string_override",
        friction: "falsy_values",
    },
    FrictionRule {
        pattern: "truthy",
        operation: "avoid_truthiness_checks",
        constraint: "avoid_truthiness_fallbacks",
        edge_case: "empty_string_override",
        friction: "truthiness_bug",
    },
    FrictionRule {
        pattern: "empty string",
        operation: "preserve_empty_string",
        constraint: "preserve_empty_string_override",
        edge_case: "empty_string_override",
        friction: "empty_string_override",
    },
    FrictionRule {
        pattern: "\"\"",
        operation: "preserve_empty_string",
        constraint: "preserve_empty_string_override",
        edge_case: "empty_string_override",
        friction: "empty_string_literal",
    },
    FrictionRule {
        pattern: "fallback",
        operation: "apply_fallback_semantics",
        constraint: "fallback_only_for_null_or_missing",
        edge_case: "null_fallback_only",
        friction: "fallback_semantics",
    },
    FrictionRule {
        pattern: "override",
        operation: "preserve_explicit_overrides",
        constraint: "explicit_overrides_win",
        edge_case: "zero_value_override",
        friction: "explicit_overrides",
    },
    FrictionRule {
        pattern: "zero value",
        operation: "preserve_zero_values",
        constraint: "preserve_zero_overrides",
        edge_case: "zero_value_override",
        friction: "zero_value_override",
    },
    FrictionRule {
        pattern: "zero-value",
        operation: "preserve_zero_values",
        constraint: "preserve_zero_overrides",
        edge_case: "zero_value_override",
        friction: "zero_value_override",
    },
    FrictionRule {
        pattern: "coalesce",
        operation: "use_nullish_coalescing",
        constraint: "coalesce_only_nullish",
        edge_case: "null_fallback_only",
        friction: "nullish_coalescing",
    },
    FrictionRule {
        pattern: "nullish",
        operation: "use_nullish_coalescing",
        constraint: "coalesce_only_nullish",
        edge_case: "null_fallback_only",
        friction: "nullish_coalescing",
    },
];

impl FrictionCategory {
    const ALL: [FrictionCategory; 4] = [
        FrictionCategory::DuplicateDedup,
        FrictionCategory::MissingFieldSchema,
        FrictionCategory::TemporalBoundaryWindow,
        FrictionCategory::FalsyFallbackOverride,
    ];

    fn family(self) -> &'static str {
        match self {
            FrictionCategory::DuplicateDedup => REQUIREMENT_FAMILY_DUPLICATE_DEDUP,
            FrictionCategory::MissingFieldSchema => REQUIREMENT_FAMILY_MISSING_FIELD_SCHEMA,
            FrictionCategory::TemporalBoundaryWindow => REQUIREMENT_FAMILY_TEMPORAL_BOUNDARY_WINDOW,
            FrictionCategory::FalsyFallbackOverride => REQUIREMENT_FAMILY_FALSY_FALLBACK_OVERRIDE,
        }
    }

    fn description(self) -> &'static str {
        match self {
            FrictionCategory::DuplicateDedup => "duplicate-key/deduplication friction",
            FrictionCategory::MissingFieldSchema => "missing-field/schema-parse friction",
            FrictionCategory::TemporalBoundaryWindow => "temporal/window-boundary friction",
            FrictionCategory::FalsyFallbackOverride => "falsy/fallback override friction",
        }
    }

    fn rules(self) -> &'static [FrictionRule] {
        match self {
            FrictionCategory::DuplicateDedup => DUPLICATE_RULES,
            FrictionCategory::MissingFieldSchema => MISSING_FIELD_RULES,
            FrictionCategory::TemporalBoundaryWindow => BOUNDARY_RULES,
            FrictionCategory::FalsyFallbackOverride => FALSY_RULES,
        }
    }
}

#[derive(Default)]
struct CategoryAccumulator {
    matched_keys: BTreeSet<String>,
    evidence_refs: BTreeSet<String>,
    operations: BTreeSet<String>,
    constraints: BTreeSet<String>,
    edge_cases: BTreeSet<String>,
    friction: BTreeSet<String>,
}

fn summarize_refs(refs: &[String]) -> String {
    const MAX_REFS: usize = 6;
    if refs.len() <= MAX_REFS {
        refs.join(", ")
    } else {
        format!(
            "{}, +{} more",
            refs[..MAX_REFS].join(", "),
            refs.len() - MAX_REFS
        )
    }
}

/// Extract grounded, domain-specific task requirements and stress parameters
/// from task objectives or session/event evidence. Raw transcript text is only
/// scanned for domain keywords and is never returned.
pub(crate) fn extract_grounded_task_requirements(
    conn: &Connection,
    project_id: Option<i64>,
    from: Option<&str>,
    to: Option<&str>,
) -> anyhow::Result<(
    TemplateStressParams,
    Vec<ExtractedTaskRequirements>,
    Vec<String>,
)> {
    let has_sessions = table_exists(conn, "sessions");
    let has_events = table_exists(conn, "events") && has_sessions;
    let has_tasks = table_exists(conn, "tasks");
    let has_task_sessions = table_exists(conn, "task_sessions") && has_sessions;
    let has_identity = table_exists(conn, "project_identity");
    let has_task_session_col = has_tasks && column_exists(conn, "tasks", "session_id");

    let session_project_clause = if has_identity {
        "(?3 IS NULL OR s.project_id = ?3 OR s.project_id IN (SELECT project_id FROM project_identity WHERE canonical_project_id = ?3))"
    } else {
        "(?3 IS NULL OR s.project_id = ?3)"
    };
    let task_project_clause = if has_identity {
        "(?3 IS NULL OR t.project_id = ?3 OR t.project_id IN (SELECT project_id FROM project_identity WHERE canonical_project_id = ?3))"
    } else {
        "(?3 IS NULL OR t.project_id = ?3)"
    };

    let mut scoped_session_ids: Vec<String> = Vec::new();
    if has_sessions {
        let sql = format!(
            "SELECT s.id FROM sessions s
             WHERE (?1 IS NULL OR substr(COALESCE(s.started_at,''),1,10) >= ?1)
               AND (?2 IS NULL OR substr(COALESCE(s.started_at,''),1,10) <= ?2)
               AND {session_project_clause}
             ORDER BY s.id"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params![from, to, project_id], |row| {
            row.get::<_, String>(0)
        })?;
        for row in rows {
            scoped_session_ids.push(row?);
        }
    }

    let mut docs: Vec<EvidenceDocument> = Vec::new();
    let has_scoped_tasks = if has_tasks {
        let sql = format!(
            "SELECT COUNT(*) FROM tasks t
             WHERE (?1 IS NULL OR substr(COALESCE(t.created_at,''),1,10) >= ?1)
               AND (?2 IS NULL OR substr(COALESCE(t.created_at,''),1,10) <= ?2)
               AND {task_project_clause}"
        );
        conn.query_row(&sql, rusqlite::params![from, to, project_id], |row| {
            row.get::<_, i64>(0)
        })
        .unwrap_or(0)
            > 0
    } else {
        false
    };

    if has_scoped_tasks {
        let sql = if has_task_session_col {
            format!(
                "SELECT t.id, COALESCE(t.title,''), COALESCE(t.objective,''), COALESCE(t.session_id,'')
                 FROM tasks t
                 WHERE (?1 IS NULL OR substr(COALESCE(t.created_at,''),1,10) >= ?1)
                   AND (?2 IS NULL OR substr(COALESCE(t.created_at,''),1,10) <= ?2)
                   AND {task_project_clause}
                 ORDER BY t.id"
            )
        } else {
            format!(
                "SELECT t.id, COALESCE(t.title,''), COALESCE(t.objective,''), ''
                 FROM tasks t
                 WHERE (?1 IS NULL OR substr(COALESCE(t.created_at,''),1,10) >= ?1)
                   AND (?2 IS NULL OR substr(COALESCE(t.created_at,''),1,10) <= ?2)
                   AND {task_project_clause}
                 ORDER BY t.id"
            )
        };
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params![from, to, project_id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        let mut tasks: Vec<(i64, String, String, String)> = Vec::new();
        for row in rows {
            tasks.push(row?);
        }
        for (task_id, title, objective, session_id) in tasks {
            let mut linked_sessions: Vec<String> = Vec::new();
            if !session_id.trim().is_empty() {
                linked_sessions.push(session_id);
            } else if has_task_sessions {
                let mut link_stmt = conn.prepare(
                    "SELECT session_id FROM task_sessions WHERE task_id = ?1 ORDER BY session_id",
                )?;
                let link_rows = link_stmt
                    .query_map(rusqlite::params![task_id], |row| row.get::<_, String>(0))?;
                for link in link_rows {
                    linked_sessions.push(link?);
                }
            }
            let mut text = format!("{title} {objective}");
            if has_events {
                for sid in &linked_sessions {
                    if let Ok(mut ev_stmt) = conn.prepare(
                        "SELECT COALESCE(content,'') FROM events
                         WHERE session_id = ?1 AND is_error = 1
                           AND content IS NOT NULL AND trim(content) != ''
                         ORDER BY seq",
                    ) {
                        if let Ok(ev_rows) =
                            ev_stmt.query_map(rusqlite::params![sid], |row| row.get::<_, String>(0))
                        {
                            for ev in ev_rows.flatten() {
                                text.push(' ');
                                text.push_str(&ev);
                            }
                        }
                    }
                }
            }
            // Attribute task evidence only to the sessions the task is
            // actually linked to (restricted to the requested scope).
            // Replicating one task's text across every scoped session would
            // fabricate "N of N sessions (100.0%)" friction claims with
            // identical evidence refs for every category.
            let target_sessions: Vec<String> = if scoped_session_ids.is_empty() {
                linked_sessions
            } else {
                let scoped: BTreeSet<String> = scoped_session_ids.iter().cloned().collect();
                linked_sessions
                    .into_iter()
                    .filter(|sid| scoped.contains(sid))
                    .collect()
            };
            if target_sessions.is_empty() {
                docs.push(EvidenceDocument {
                    scope_key: format!("task:{task_id}"),
                    evidence_ref: format!("task:{task_id}"),
                    text,
                });
            } else {
                for sid in target_sessions {
                    docs.push(EvidenceDocument {
                        scope_key: format!("session:{sid}"),
                        evidence_ref: format!("session:{sid}"),
                        text: text.clone(),
                    });
                }
            }
        }
    } else if has_sessions && !scoped_session_ids.is_empty() {
        for sid in &scoped_session_ids {
            let mut text = conn
                .query_row(
                    "SELECT COALESCE(title,'') FROM sessions WHERE id = ?1",
                    rusqlite::params![sid],
                    |row| row.get::<_, String>(0),
                )
                .unwrap_or_default();
            if has_events {
                let mut ev_stmt = conn.prepare(
                    "SELECT COALESCE(content,'') FROM events
                     WHERE session_id = ?1 AND content IS NOT NULL AND trim(content) != ''
                     ORDER BY seq",
                )?;
                let ev_rows =
                    ev_stmt.query_map(rusqlite::params![sid], |row| row.get::<_, String>(0))?;
                for ev in ev_rows {
                    text.push(' ');
                    text.push_str(&ev?);
                }
            }
            docs.push(EvidenceDocument {
                scope_key: format!("session:{sid}"),
                evidence_ref: format!("session:{sid}"),
                text,
            });
        }
    }

    let distinct_doc_keys: BTreeSet<String> =
        docs.iter().map(|doc| doc.scope_key.clone()).collect();
    let total_scope_sessions = scoped_session_ids.len().max(distinct_doc_keys.len());

    let mut accumulators: Vec<(FrictionCategory, CategoryAccumulator)> = FrictionCategory::ALL
        .iter()
        .copied()
        .map(|category| (category, CategoryAccumulator::default()))
        .collect();
    for doc in &docs {
        let lower = doc.text.to_ascii_lowercase();
        if lower.trim().is_empty() {
            continue;
        }
        for (category, acc) in accumulators.iter_mut() {
            let mut matched = false;
            for rule in category.rules() {
                if lower.contains(rule.pattern) {
                    matched = true;
                    acc.operations.insert(rule.operation.to_string());
                    acc.constraints.insert(rule.constraint.to_string());
                    acc.edge_cases.insert(rule.edge_case.to_string());
                    acc.friction.insert(rule.friction.to_string());
                }
            }
            if matched {
                acc.matched_keys.insert(doc.scope_key.clone());
                acc.evidence_refs.insert(doc.evidence_ref.clone());
            }
        }
    }

    let mut stress = TemplateStressParams::default();
    let mut requirements: Vec<ExtractedTaskRequirements> = Vec::new();
    let mut evidence_summary: Vec<String> = Vec::new();
    let mut all_edge_cases: BTreeSet<String> = BTreeSet::new();

    for (category, acc) in accumulators {
        let matched_sessions = acc.matched_keys.len();
        if matched_sessions == 0 {
            continue;
        }
        let prevalence_ratio = if total_scope_sessions > 0 {
            (matched_sessions as f64 / total_scope_sessions as f64).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let threshold_met =
            matched_sessions >= 2 && (total_scope_sessions < 10 || prevalence_ratio >= 0.08);
        if !threshold_met {
            continue;
        }
        match category {
            FrictionCategory::DuplicateDedup => stress.duplicate_boost = true,
            FrictionCategory::MissingFieldSchema => stress.missing_field_boost = true,
            FrictionCategory::TemporalBoundaryWindow => stress.boundary_boost = true,
            FrictionCategory::FalsyFallbackOverride => stress.falsy_boost = true,
        }
        let evidence_refs: Vec<String> = acc.evidence_refs.iter().cloned().collect();
        let operations: Vec<String> = acc.operations.iter().cloned().collect();
        let constraints: Vec<String> = acc.constraints.iter().cloned().collect();
        let edge_cases: Vec<String> = acc.edge_cases.iter().cloned().collect();
        let historical_friction: Vec<String> = acc.friction.iter().cloned().collect();
        all_edge_cases.extend(edge_cases.iter().cloned());
        evidence_summary.push(format!(
            "{} of {} sessions ({:.1}%) involved {} (refs: {})",
            matched_sessions,
            total_scope_sessions,
            prevalence_ratio * 100.0,
            category.description(),
            summarize_refs(&evidence_refs)
        ));
        requirements.push(ExtractedTaskRequirements {
            task_family: category.family().to_string(),
            operations,
            constraints,
            edge_cases,
            historical_friction,
            evidence_refs,
            matched_session_count: matched_sessions,
            prevalence_ratio,
        });
    }

    stress.edge_cases = all_edge_cases.into_iter().collect();
    if evidence_summary.is_empty() {
        evidence_summary.push(
            "No recurring domain-specific friction threshold met; baseline balanced parameters used."
                .to_string(),
        );
    }
    Ok((stress, requirements, evidence_summary))
}

async fn api_python_exec_catalog() -> Response {
    let entries = catalog_entries();
    (StatusCode::OK, Json::<Vec<PythonExecCatalogEntry>>(entries)).into_response()
}

async fn api_generate_python_exec(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let mut req: GeneratePythonExecRequest = if body.is_empty() {
        GeneratePythonExecRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(req) => req,
            Err(err) => {
                return err_response(
                    StatusCode::BAD_REQUEST,
                    format!("invalid python_exec request JSON: {err}"),
                )
            }
        }
    };
    let conn = state.db.conn.lock().unwrap();
    // Never persist a duplicate name: append " (2)", " (3)", ... when a
    // benchmark with the same name already exists.
    let base_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Python Executable Capability Benchmark")
        .to_string();
    match unique_benchmark_name(&conn, &base_name) {
        Ok(unique) => req.name = Some(unique),
        Err(e) => return err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
    match generate_python_exec_benchmark(&conn, &req) {
        Ok(detail) => (StatusCode::OK, Json::<BenchmarkDetail>(detail)).into_response(),
        Err(e) => {
            let message = e.to_string();
            let status = if message.contains("unknown python_exec task_id") {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            err_response(status, message)
        }
    }
}

async fn api_generate_personalized(
    State(state): State<Arc<AppState>>,
    Json(mut req): Json<PersonalizedSuiteRequest>,
) -> Response {
    if req.use_fireworks_params && !state.fireworks().semantic_ready() {
        return err_response(
            StatusCode::BAD_REQUEST,
            "Fireworks is not configured. Add an API key in Settings",
        );
    }
    // Only recompute the deterministic fingerprint when the client did not
    // send refined capability weights. Preserve refined weights and method.
    if req.capability_weights.is_none() {
        let suite_type = req.suite_type.trim().to_ascii_lowercase();
        let suite_type = if suite_type.is_empty() {
            "daily_driver"
        } else {
            suite_type.as_str()
        };
        let period_from = req.period_from.clone();
        let period_to = req.period_to.clone();
        let fingerprint = match run_read_only(state.db.clone(), move |conn| {
            workload::compute_workload_fingerprint(
                conn,
                period_from.as_deref(),
                period_to.as_deref(),
            )
        })
        .await
        {
            Ok(fingerprint) => fingerprint,
            Err(e) => return err_response(StatusCode::INTERNAL_SERVER_ERROR, e),
        };
        if let Some(suite) = fingerprint
            .suites
            .into_iter()
            .find(|suite| suite.suite_type == suite_type)
        {
            if suite
                .capability_weights
                .values()
                .any(|weight| *weight > 0.0)
            {
                req.capability_weights = Some(suite.capability_weights);
            }
        }
        if req.fingerprint_method.is_none() {
            req.fingerprint_method = Some("deterministic".to_string());
        }
    }
    if req.stress_params.is_none()
        || req.evidence_summary.is_none()
        || req.extracted_requirements.is_none()
    {
        let period_from = req.period_from.clone();
        let period_to = req.period_to.clone();
        let project_id = req.project_id;
        let derived = match run_read_only(state.db.clone(), move |conn| {
            extract_grounded_task_requirements(
                conn,
                project_id,
                period_from.as_deref(),
                period_to.as_deref(),
            )
        })
        .await
        {
            Ok(derived) => derived,
            Err(e) => return err_response(StatusCode::INTERNAL_SERVER_ERROR, e),
        };
        let (derived_params, derived_requirements, derived_evidence) = derived;
        if req.stress_params.is_none() {
            req.stress_params = Some(derived_params);
        }
        if req.extracted_requirements.is_none() {
            req.extracted_requirements = Some(derived_requirements);
        }
        if req.evidence_summary.is_none() {
            req.evidence_summary = Some(derived_evidence);
        }
    }
    // Never persist a duplicate name: append " (2)", " (3)", ... when a
    // benchmark with the same name already exists.
    {
        let suite_type_label = {
            let normalized = req.suite_type.trim().to_ascii_lowercase();
            if normalized.is_empty() {
                "daily_driver".to_string()
            } else {
                normalized
            }
        };
        let base_name = req
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("Personalized {suite_type_label} suite"));
        let conn = state.db.conn.lock().unwrap();
        match unique_benchmark_name(&conn, &base_name) {
            Ok(unique) => req.name = Some(unique),
            Err(e) => return err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        }
    }
    let model = state
        .fireworks()
        .config
        .model
        .clone()
        .unwrap_or_else(|| "unconfigured".to_string());
    let fireworks = state.fireworks();
    let backend: Option<&dyn SemanticBackend> = if fireworks.semantic_ready() {
        Some(&fireworks)
    } else {
        None
    };
    match generate_personalized_suite(
        state.db.conn.clone(),
        backend,
        &model,
        &req,
        &CancellationToken::new(),
    )
    .await
    {
        Ok(detail) => (StatusCode::OK, Json::<BenchmarkDetail>(detail)).into_response(),
        Err(e) => err_response(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

async fn api_from_session(
    State(state): State<Arc<AppState>>,
    Json(req): Json<FromSessionRequest>,
) -> Response {
    let model = state
        .fireworks()
        .config
        .model
        .clone()
        .unwrap_or_else(|| "unconfigured".to_string());
    let fireworks = state.fireworks();
    let result = if fireworks.semantic_ready() {
        generate_benchmark_from_session(
            state.db.conn.clone(),
            Some(&fireworks),
            &model,
            &req,
            &CancellationToken::new(),
        )
        .await
    } else {
        generate_benchmark_from_session(
            state.db.conn.clone(),
            None,
            &model,
            &req,
            &CancellationToken::new(),
        )
        .await
    };
    match result {
        Ok(detail) => (StatusCode::OK, Json::<BenchmarkDetail>(detail)).into_response(),
        Err(e) => err_response(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

async fn api_import(
    State(state): State<Arc<AppState>>,
    Json(body): Json<serde_json::Value>,
) -> Response {
    let (content, format_hint) = if let Some(content) = body.get("content").and_then(|v| v.as_str())
    {
        let format_hint = body
            .get("format")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        (content.to_string(), format_hint)
    } else {
        (
            serde_json::to_string(&body).unwrap_or_default(),
            Some("json".to_string()),
        )
    };
    let conn = state.db.conn.lock().unwrap();
    match import_benchmark(&conn, &content, format_hint.as_deref()) {
        Ok(detail) => {
            let imported_tasks = detail.tasks.len();
            (
                StatusCode::OK,
                Json(ImportBenchmarkResponse {
                    benchmark: detail,
                    imported_tasks,
                }),
            )
                .into_response()
        }
        Err(e) => err_response(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct ExportQuery {
    pub format: Option<String>,
}

async fn api_export_benchmark(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Query(q): Query<ExportQuery>,
) -> Response {
    let format = ExportFormat::parse(q.format.as_deref());
    let conn = state.db.conn.lock().unwrap();
    match export_benchmark(&conn, id, format) {
        Ok(text) => {
            let content_type = match format {
                ExportFormat::Json => "application/json; charset=utf-8",
                ExportFormat::Jsonl => "application/x-ndjson; charset=utf-8",
            };
            let ext = match format {
                ExportFormat::Json => "json",
                ExportFormat::Jsonl => "jsonl",
            };
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, content_type)
                .header(
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"benchmark-{id}.{ext}\""),
                )
                .body(Body::from(text))
                .unwrap_or_else(|_| {
                    err_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "failed to build response",
                    )
                })
        }
        Err(e) => {
            let status = if e.to_string().contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::INTERNAL_SERVER_ERROR
            };
            err_response(status, e.to_string())
        }
    }
}

async fn api_validate_benchmark(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    body: Bytes,
) -> Response {
    // `ValidateBenchmarkRequest.run_execution_check` defaults to false, but
    // the UI posts an empty body. Inspect the raw JSON to learn whether the
    // caller explicitly set the flag; only an explicit `false` keeps the
    // structural-only validation.
    let (request, explicit_run_execution_check): (ValidateBenchmarkRequest, Option<bool>) =
        if body.is_empty() {
            (ValidateBenchmarkRequest::default(), None)
        } else {
            let raw: serde_json::Value = match serde_json::from_slice(&body) {
                Ok(value) => value,
                Err(err) => {
                    return err_response(
                        StatusCode::BAD_REQUEST,
                        format!("invalid validate request JSON: {err}"),
                    )
                }
            };
            let explicit = raw
                .get("run_execution_check")
                .and_then(|value| value.as_bool());
            let request: ValidateBenchmarkRequest = match serde_json::from_value(raw) {
                Ok(req) => req,
                Err(err) => {
                    return err_response(
                        StatusCode::BAD_REQUEST,
                        format!("invalid validate request JSON: {err}"),
                    )
                }
            };
            (request, explicit)
        };
    let conn = state.db.conn.lock().unwrap();
    let run_execution_check = match explicit_run_execution_check {
        Some(explicit) => explicit,
        None => {
            // python_exec suites need the execution self-check; structural-only
            // validation would demote every freshly generated task.
            benchmark_requires_execution_check(&conn, id).unwrap_or(request.run_execution_check)
        }
    };
    match validate_benchmark_tasks_with_options(&conn, id, run_execution_check) {
        Ok(response) => {
            (StatusCode::OK, Json::<ValidateBenchmarkResponse>(response)).into_response()
        }
        Err(e) => {
            let status = if e.to_string().contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            err_response(status, e.to_string())
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ModelAdvisorQuery {
    pub tasks: Option<i64>,
    pub eval_mode: Option<String>,
    pub objective: Option<String>,
    pub max_cost_usd: Option<f64>,
}

async fn api_model_advisor(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ModelAdvisorQuery>,
) -> Response {
    let conn = state.db.conn.lock().unwrap();
    match compute_advisor(
        &conn,
        q.tasks.unwrap_or(50),
        q.eval_mode.as_deref().unwrap_or("patch"),
        q.objective.as_deref().unwrap_or("authoring"),
        q.max_cost_usd,
    ) {
        Ok(response) => (StatusCode::OK, Json::<ModelAdvisorResponse>(response)).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_sync_aa_catalog(State(state): State<Arc<AppState>>) -> Response {
    match sync_aa_api_v2(state.db.conn.clone()).await {
        Ok(response) => (StatusCode::OK, Json(response)).into_response(),
        Err(e) => {
            let message = e.to_string();
            let status = if message.contains("ARTIFICIAL_ANALYSIS_API_KEY is not configured") {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::BAD_GATEWAY
            };
            err_response(status, message)
        }
    }
}

async fn api_audit_benchmark(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    body: Bytes,
) -> Response {
    let request: AuditRequest = if body.is_empty() {
        AuditRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(req) => req,
            Err(err) => {
                return err_response(
                    StatusCode::BAD_REQUEST,
                    format!("invalid audit request JSON: {err}"),
                )
            }
        }
    };
    // Only call the external Fireworks auditor when the caller explicitly
    // requested model-backed auditing. Empty-body `{}` requests run the fast
    // deterministic audit (backend = None) so the endpoint never blocks on a
    // slow or unreachable provider; explicit model audits fall back to the
    // deterministic result on provider error/timeout (see audit_benchmark).
    let use_model = request.use_model.unwrap_or(false);
    let default_model = if use_model {
        state
            .fireworks()
            .config
            .model
            .clone()
            .unwrap_or_else(|| "deterministic-audit".to_string())
    } else {
        "deterministic-audit".to_string()
    };
    let fireworks = state.fireworks();
    let backend: Option<&dyn SemanticBackend> = if use_model && fireworks.semantic_ready() {
        Some(&fireworks)
    } else {
        None
    };
    match audit_benchmark(
        state.db.conn.clone(),
        backend,
        &default_model,
        id,
        &request,
        &CancellationToken::new(),
    )
    .await
    {
        Ok(response) => (StatusCode::OK, Json(response)).into_response(),
        Err(e) => {
            let status = if e.to_string().contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            err_response(status, e.to_string())
        }
    }
}

async fn api_list_audits(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Response {
    let conn = state.db.conn.lock().unwrap();
    if let Err(e) = super::builder::get_benchmark_row(&conn, id) {
        return err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
    }
    match super::builder::get_benchmark_row(&conn, id) {
        Ok(Some(_)) => {}
        Ok(None) => {
            return err_response(StatusCode::NOT_FOUND, format!("benchmark {id} not found"))
        }
        Err(e) => return err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
    match list_audits(&conn, id) {
        Ok(audits) => (StatusCode::OK, Json::<Vec<BenchmarkTaskAudit>>(audits)).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct HarnessAttributionQuery {
    pub range: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub project_id: Option<i64>,
    pub min_sessions: Option<i64>,
}

async fn api_harness_attribution(
    State(state): State<Arc<AppState>>,
    uri: axum::http::Uri,
    Query(q): Query<HarnessAttributionQuery>,
) -> Response {
    let kind = q.range.unwrap_or_default();
    match crate::reports::respond(&state, &uri, &kind, move |conn, maker, key| {
        maker.report(conn, key, || {
            get_harness_attribution(
                conn,
                q.from.as_deref(),
                q.to.as_deref(),
                q.project_id,
                q.min_sessions.unwrap_or(2),
            )
        })
    })
    .await
    {
        Ok(response) => response,
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

fn openrouter_config(state: &AppState) -> crate::config::OpenRouterConfig {
    crate::config::AppConfig::load()
        .unwrap_or_else(|_| state.config.clone())
        .openrouter
}

fn build_hybrid_arena_provider(state: &AppState) -> HybridArenaProvider {
    let fireworks = if state.fireworks().is_configured() {
        Some(FireworksArenaProvider::new(state.fireworks()))
    } else {
        None
    };
    let openrouter_cfg = openrouter_config(state);
    let (api_key, _) = openrouter_cfg.effective_api_key();
    let openrouter =
        api_key.map(|key| OpenRouterArenaProvider::new(key, openrouter_cfg.effective_base_url()));
    HybridArenaProvider::new(fireworks, openrouter)
}

fn validate_arena_models(provider: &HybridArenaProvider, models: &[String]) -> Result<(), String> {
    if models.iter().all(|model| model.trim().is_empty()) {
        return Err("at least one model is required".to_string());
    }
    for model in models {
        let trimmed = model.trim();
        if trimmed.is_empty() {
            continue;
        }
        provider.ensure_routable(trimmed)?;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
pub struct CuratedArenaModel {
    pub id: String,
    pub label: String,
    pub provider: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ArenaProvidersResponse {
    pub openrouter_configured: bool,
    pub fireworks_configured: bool,
    pub curated_models: Vec<CuratedArenaModel>,
}

fn curated_openrouter_models() -> Vec<CuratedArenaModel> {
    [
        ("anthropic/claude-sonnet-5.5", "Claude Sonnet 5.5"),
        ("anthropic/claude-opus-5.5", "Claude Opus 5.5"),
        ("openai/gpt-5.6-luna", "GPT-5.6"),
        ("google/gemini-3.8-flash", "Gemini 3.8 Flash"),
        ("deepseek/deepseek-chat", "DeepSeek Chat"),
    ]
    .into_iter()
    .map(|(id, label)| CuratedArenaModel {
        id: id.to_string(),
        label: label.to_string(),
        provider: "openrouter".to_string(),
    })
    .collect()
}

async fn api_arena_providers(State(state): State<Arc<AppState>>) -> Response {
    let openrouter_cfg = openrouter_config(&state);
    let openrouter_configured = openrouter_cfg.effective_api_key().0.is_some();
    let fireworks_configured = state.fireworks().is_configured();
    let mut curated_models = if openrouter_configured {
        curated_openrouter_models()
    } else {
        Vec::new()
    };
    if fireworks_configured {
        // `auto` first: it picks a model for each request.
        let mut ids = vec!["auto".to_string()];
        // Without a connection the router can still be chosen.
        ids.extend(state.fireworks().list_models().await.unwrap_or_default());
        curated_models.extend(ids.into_iter().map(|id| CuratedArenaModel {
            label: if id == "auto" {
                "Nexus router: picks a model for each request".to_string()
            } else {
                String::new()
            },
            provider: "fireworks".to_string(),
            id,
        }));
    }
    (
        StatusCode::OK,
        Json(ArenaProvidersResponse {
            openrouter_configured,
            fireworks_configured,
            curated_models,
        }),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
struct HarnessQuery {
    #[serde(default)]
    quick: bool,
}

/// Coding agents on this computer. Some take seconds to list their models, so
/// this is not part of the providers.
async fn api_arena_harnesses(
    State(state): State<Arc<AppState>>,
    Query(query): Query<HarnessQuery>,
) -> Response {
    let used = harness::used_by_all(&state.db.conn.lock().unwrap());
    match tokio::task::spawn_blocking(move || harness::installed(&used, query.quick)).await {
        Ok(list) => (StatusCode::OK, Json(list)).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

/// A coding agent writes files and starts programs, so it needs permission.
fn agents_allowed(models: &[String], allow_local_exec: bool) -> Result<(), String> {
    let agent = models.iter().any(|m| harness::Harness::parse(m).is_some());
    if agent && !allow_local_exec {
        return Err("coding agents run programs on this computer; allow this first".to_string());
    }
    Ok(())
}

async fn api_start_run(
    State(state): State<Arc<AppState>>,
    Json(req): Json<StartArenaRequest>,
) -> Response {
    if let Err(e) = agents_allowed(&req.models, req.allow_local_exec) {
        return err_response(StatusCode::BAD_REQUEST, e);
    }
    let hybrid = build_hybrid_arena_provider(&state);
    if let Err(e) = validate_arena_models(&hybrid, &req.models) {
        return err_response(StatusCode::BAD_REQUEST, e);
    }
    let provider: Arc<dyn ArenaProvider> = Arc::new(hybrid);
    let token = CancellationToken::new();
    match start_arena_run(state.db.conn.clone(), provider, req, token).await {
        Ok(run_id) => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({"run_id": run_id, "status": "queued"})),
        )
            .into_response(),
        Err(e) => err_response(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

async fn api_list_runs(State(state): State<Arc<AppState>>) -> Response {
    let conn = state.db.conn.lock().unwrap();
    match list_runs(&conn) {
        Ok(runs) => (StatusCode::OK, Json::<Vec<ArenaRun>>(runs)).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_get_run(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Response {
    let conn = state.db.conn.lock().unwrap();
    match get_run_detail(&conn, id) {
        Ok(Some(detail)) => (StatusCode::OK, Json::<ArenaRunDetail>(detail)).into_response(),
        Ok(None) => err_response(StatusCode::NOT_FOUND, format!("arena run {id} not found")),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_cancel_run(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Response {
    let conn = state.db.conn.lock().unwrap();
    match cancel_run(&conn, id) {
        Ok(cancelled) => (
            StatusCode::OK,
            Json(serde_json::json!({"run_id": id, "cancelled": cancelled})),
        )
            .into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_start_ab_run(
    State(state): State<Arc<AppState>>,
    Json(req): Json<StartContextAbRequest>,
) -> Response {
    if let Err(e) = agents_allowed(&req.models, req.allow_local_exec) {
        return err_response(StatusCode::BAD_REQUEST, e);
    }
    let hybrid = build_hybrid_arena_provider(&state);
    if let Err(e) = validate_arena_models(&hybrid, &req.models) {
        return err_response(StatusCode::BAD_REQUEST, e);
    }
    let provider: Arc<dyn ArenaProvider> = Arc::new(hybrid);
    match start_ab_run(state.db.conn.clone(), provider, &req).await {
        Ok(resp) => (StatusCode::ACCEPTED, Json(resp)).into_response(),
        Err(AbRunError::BadRequest(msg)) => err_response(StatusCode::BAD_REQUEST, msg),
        Err(AbRunError::NotFound(msg)) => err_response(StatusCode::NOT_FOUND, msg),
        Err(AbRunError::Internal(err)) => {
            err_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
        }
    }
}

async fn api_list_ab_runs(State(state): State<Arc<AppState>>) -> Response {
    let conn = state.db.conn.lock().unwrap();
    match list_ab_runs(&conn) {
        Ok(runs) => (StatusCode::OK, Json::<Vec<ContextAbRunSummary>>(runs)).into_response(),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_get_ab_run(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> Response {
    let conn = state.db.conn.lock().unwrap();
    match get_ab_run_detail(&conn, id) {
        Ok(Some(detail)) => (StatusCode::OK, Json::<ContextAbRunDetail>(detail)).into_response(),
        Ok(None) => err_response(
            StatusCode::NOT_FOUND,
            format!("arena ab run {id} not found"),
        ),
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::benchmarks::builder::{create_benchmark, insert_task};
    use crate::benchmarks::schema::{NewBenchmark, NewBenchmarkTask};
    use crate::config::AppConfig;
    use crate::database::Database;
    use crate::inference::{FireworksClient, InferenceConfig};
    use rusqlite::Connection;
    use std::path::PathBuf;
    use std::sync::Mutex;

    fn test_state(fireworks_ready: bool) -> Arc<AppState> {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../migrations/001_initial.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../../migrations/006_optimizer_artifacts.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../../migrations/007_benchmarks_arena.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../../migrations/008_environments_lab.sql"))
            .unwrap();
        crate::database::ensure_environment_execution_columns(&conn).unwrap();
        let db = Database {
            path: PathBuf::from(":memory:"),
            conn: Arc::new(Mutex::new(conn)),
        };
        let fireworks = if fireworks_ready {
            let cfg = InferenceConfig {
                model: Some("accounts/fireworks/models/test".to_string()),
                ..InferenceConfig::default()
            };
            FireworksClient::from_config(
                Some("test-key".to_string()),
                "http://127.0.0.1:1".to_string(),
                cfg,
            )
        } else {
            FireworksClient::from_config(
                None,
                "http://127.0.0.1:1".to_string(),
                InferenceConfig::default(),
            )
        };
        let config = AppConfig::default();
        let scan_status = Arc::default();
        let writer = crate::engine::queue::Writer::start(
            db.clone(),
            config.clone(),
            Arc::clone(&scan_status),
            None,
        );
        Arc::new(AppState {
            db,
            fireworks_client: Arc::new(std::sync::RwLock::new(fireworks)),
            config,
            scan_status,
            writer,
            demo_mode: false,
        })
    }

    fn seed_benchmark_and_artifact(conn: &Connection) -> (i64, i64) {
        let bid = create_benchmark(
            conn,
            &NewBenchmark {
                name: "API AB Test".to_string(),
                description: None,
                version: Some("1".to_string()),
                origin: Some("synthetic".to_string()),
                language: Some("Rust".to_string()),
            },
        )
        .unwrap();
        insert_task(
            conn,
            bid,
            &NewBenchmarkTask {
                title: "Echo 1".to_string(),
                category: Some("feature_dev".to_string()),
                difficulty: Some("easy".to_string()),
                origin: Some("synthetic".to_string()),
                source_session_id: None,
                prompt: "Return 1".to_string(),
                starter_code: None,
                constraints_json: None,
                verification_type: "exact_match".to_string(),
                verification_spec_json: r#"{"expected":"1"}"#.to_string(),
                reference_solution: Some("1".to_string()),
                validation_status: None,
                validation_report_json: None,
            },
        )
        .unwrap();
        conn.execute(
            "INSERT INTO generated_artifacts (
                artifact_type, target_path, title, content, created_at
             ) VALUES ('claude_md', 'CLAUDE.md', 'Test Context', 'Return only digits.', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        let aid = conn.last_insert_rowid();
        (bid, aid)
    }

    async fn read_json(resp: Response) -> (StatusCode, serde_json::Value) {
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let val = serde_json::from_slice(&bytes).unwrap();
        (status, val)
    }

    #[tokio::test]
    async fn harness_attribution_falls_back_to_shared_conn_for_memory_db() {
        // In-memory test databases cannot open a read-only WAL connection, so
        // the endpoint must fall back to the shared connection and still work.
        let state = test_state(false);
        {
            let conn = state.db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO sessions (id, source_name, primary_model, started_at, ended_at, cwd)
                 VALUES ('s-harness','claude_code','gpt-5','2026-01-01T10:00:00Z','2026-01-01T11:00:00Z','/tmp/repo')",
                [],
            )
            .unwrap();
        }
        let resp = api_harness_attribution(
            State(state),
            axum::http::Uri::from_static("/api/analytics/harness-attribution"),
            Query(HarnessAttributionQuery {
                range: None,
                from: None,
                to: None,
                project_id: None,
                min_sessions: None,
            }),
        )
        .await;
        let (status, body) = read_json(resp).await;
        assert_eq!(status, StatusCode::OK, "body: {body}");
        assert!(
            body.get("generated_at").is_some() || body.get("rows").is_some() || !body.is_null()
        );
    }

    #[tokio::test]
    async fn ab_endpoints_enforce_validation_and_return_contracts() {
        // 1. Unconfigured Fireworks -> 400
        let unconfigured = test_state(false);
        let (bid, aid) = {
            let conn = unconfigured.db.conn.lock().unwrap();
            seed_benchmark_and_artifact(&conn)
        };
        let resp = api_start_ab_run(
            State(unconfigured),
            Json(StartContextAbRequest {
                benchmark_id: bid,
                models: vec!["m1".to_string()],
                artifact_id: Some(aid),
                optimized_context: None,
                context_label: None,
                attempts_per_task: None,
                concurrency: None,
                max_output_tokens: None,
                spend_limit_usd: None,
                allow_local_exec: false,
            }),
        )
        .await;
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST);

        // 2. Configured Fireworks: test 400 (no context), 404 (missing benchmark/artifact), 202 (valid)
        let state = test_state(true);
        let (bid, aid) = {
            let conn = state.db.conn.lock().unwrap();
            seed_benchmark_and_artifact(&conn)
        };

        let resp_no_ctx = api_start_ab_run(
            State(state.clone()),
            Json(StartContextAbRequest {
                benchmark_id: bid,
                models: vec!["m1".to_string()],
                artifact_id: None,
                optimized_context: None,
                context_label: None,
                attempts_per_task: None,
                concurrency: None,
                max_output_tokens: None,
                spend_limit_usd: None,
                allow_local_exec: false,
            }),
        )
        .await;
        assert_eq!(resp_no_ctx.status(), StatusCode::BAD_REQUEST);

        let resp_missing_bm = api_start_ab_run(
            State(state.clone()),
            Json(StartContextAbRequest {
                benchmark_id: 99999,
                models: vec!["m1".to_string()],
                artifact_id: Some(aid),
                optimized_context: None,
                context_label: None,
                attempts_per_task: None,
                concurrency: None,
                max_output_tokens: None,
                spend_limit_usd: None,
                allow_local_exec: false,
            }),
        )
        .await;
        assert_eq!(resp_missing_bm.status(), StatusCode::NOT_FOUND);

        let resp_missing_art = api_start_ab_run(
            State(state.clone()),
            Json(StartContextAbRequest {
                benchmark_id: bid,
                models: vec!["m1".to_string()],
                artifact_id: Some(99999),
                optimized_context: None,
                context_label: None,
                attempts_per_task: None,
                concurrency: None,
                max_output_tokens: None,
                spend_limit_usd: None,
                allow_local_exec: false,
            }),
        )
        .await;
        assert_eq!(resp_missing_art.status(), StatusCode::NOT_FOUND);

        let resp_ok = api_start_ab_run(
            State(state.clone()),
            Json(StartContextAbRequest {
                benchmark_id: bid,
                models: vec!["m1".to_string()],
                artifact_id: Some(aid),
                optimized_context: None,
                context_label: None,
                attempts_per_task: Some(1),
                concurrency: Some(1),
                max_output_tokens: Some(64),
                spend_limit_usd: Some(0.5),
                allow_local_exec: false,
            }),
        )
        .await;
        let (status, body) = read_json(resp_ok).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        let ab_id = body["id"].as_i64().unwrap();
        let baseline_run_id = body["baseline_run_id"].as_i64().unwrap();
        let optimized_run_id = body["optimized_run_id"].as_i64().unwrap();
        assert_eq!(body["benchmark_id"].as_i64(), Some(bid));
        assert_eq!(body["artifact_id"].as_i64(), Some(aid));
        assert_eq!(body["artifact_title"].as_str(), Some("Test Context"));
        assert_eq!(body["status"].as_str(), Some("queued"));

        // Cancel background runs so they don't linger
        {
            let conn = state.db.conn.lock().unwrap();
            let _ = cancel_run(&conn, baseline_run_id);
            let _ = cancel_run(&conn, optimized_run_id);
        }

        // 3. List & Get endpoints
        let (list_status, list_body) =
            read_json(api_list_ab_runs(State(state.clone())).await).await;
        assert_eq!(list_status, StatusCode::OK);
        assert_eq!(list_body.as_array().unwrap().len(), 1);
        assert_eq!(list_body[0]["id"].as_i64(), Some(ab_id));

        let (get_status, get_body) =
            read_json(api_get_ab_run(State(state.clone()), Path(ab_id)).await).await;
        assert_eq!(get_status, StatusCode::OK);
        assert_eq!(get_body["id"].as_i64(), Some(ab_id));
        assert_eq!(get_body["models"].as_array().unwrap().len(), 1);
        assert_eq!(get_body["matrix"].as_array().unwrap().len(), 1);

        let missing_get = api_get_ab_run(State(state), Path(99999)).await;
        assert_eq!(missing_get.status(), StatusCode::NOT_FOUND);
    }

    fn benchmark_test_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../migrations/001_initial.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../../migrations/007_benchmarks_arena.sql"))
            .unwrap();
        conn
    }

    #[test]
    fn grounded_extraction_ignores_generic_noise() {
        let conn = benchmark_test_conn();
        for idx in 0..4 {
            let session_id = format!("noise-{idx}");
            conn.execute(
                "INSERT INTO sessions (id, source_name, started_at, ended_at)
                 VALUES (?1, 'claude_code', '2026-01-01T10:00:00Z', '2026-01-01T11:00:00Z')",
                rusqlite::params![session_id],
            )
            .unwrap();
            for seq in 0..3 {
                conn.execute(
                    "INSERT INTO tool_calls (session_id, event_seq, tool_name, is_error, timestamp)
                     VALUES (?1, ?2, 'Read', 0, '2026-01-01T10:05:00Z')",
                    rusqlite::params![session_id, seq],
                )
                .unwrap();
            }
            conn.execute(
                "INSERT INTO events (session_id, seq, role, event_type, content, is_error)
                 VALUES (?1, 10, 'tool', 'tool_result', '', 0)",
                rusqlite::params![session_id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO events (session_id, seq, role, event_type, content, is_error)
                 VALUES (?1, 11, 'tool', 'tool_result', NULL, 0)",
                rusqlite::params![session_id],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO events (session_id, seq, role, event_type, content, is_error)
                 VALUES (?1, 12, 'tool', 'tool_result', ?2, 1)",
                rusqlite::params![
                    session_id,
                    "ModuleNotFoundError: No module named 'missing_dependency'"
                ],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO events (session_id, seq, role, event_type, content, is_error)
                 VALUES (?1, 13, 'user', 'message', ?2, 0)",
                rusqlite::params![
                    session_id,
                    "Please update config and default settings in the application."
                ],
            )
            .unwrap();
        }
        let (stress, requirements, evidence) =
            extract_grounded_task_requirements(&conn, None, None, None).unwrap();
        assert!(!stress.duplicate_boost);
        assert!(!stress.missing_field_boost);
        assert!(!stress.boundary_boost);
        assert!(!stress.falsy_boost);
        assert!(stress.edge_cases.is_empty());
        assert!(requirements.is_empty());
        assert_eq!(
            evidence,
            vec![
                "No recurring domain-specific friction threshold met; baseline balanced parameters used."
                    .to_string()
            ]
        );
    }

    fn seed_two_project_histories(conn: &Connection) -> (i64, i64) {
        conn.execute(
            "INSERT INTO projects (name, root_path, created_at, updated_at)
             VALUES ('Project A', '/tmp/api-project-a', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        let project_a = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO projects (name, root_path, created_at, updated_at)
             VALUES ('Project B', '/tmp/api-project-b', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        let project_b = conn.last_insert_rowid();
        for (sid, project_id, started_at) in [
            ("api-sA1", project_a, "2026-01-02T10:00:00Z"),
            ("api-sA2", project_a, "2026-01-03T10:00:00Z"),
            ("api-sB1", project_b, "2026-01-04T10:00:00Z"),
            ("api-sB2", project_b, "2026-01-05T10:00:00Z"),
        ] {
            conn.execute(
                "INSERT INTO sessions (id, source_name, project_id, started_at, ended_at)
                 VALUES (?1, 'claude_code', ?2, ?3, ?3)",
                rusqlite::params![sid, project_id, started_at],
            )
            .unwrap();
        }
        for (project_id, title, objective, session_id) in [
            (
                project_a,
                "UTC midnight window repair",
                "Deduplicate duplicate keys in an inclusive UTC date range window",
                "api-sA1",
            ),
            (
                project_a,
                "Midnight boundary dedup",
                "Handle timezone UTC midnight off-by-one window boundaries and deduplicate ids",
                "api-sA2",
            ),
            (
                project_b,
                "Falsy override and missing field schema repair",
                "Preserve falsy empty string and zero value override in fallback handling and handle KeyError NoneType missing field null values",
                "api-sB1",
            ),
            (
                project_b,
                "Missing field schema parse and falsy fallback",
                "Handle KeyError NoneType missing field and null values during schema parse while preserving falsy empty string override",
                "api-sB2",
            ),
        ] {
            conn.execute(
                "INSERT INTO tasks (project_id, title, objective, created_at, updated_at)
                 VALUES (?1, ?2, ?3, '2026-01-06T00:00:00Z', '2026-01-06T00:00:00Z')",
                rusqlite::params![project_id, title, objective],
            )
            .unwrap();
            let task_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO task_sessions (task_id, session_id) VALUES (?1, ?2)",
                rusqlite::params![task_id, session_id],
            )
            .unwrap();
        }
        (project_a, project_b)
    }

    #[test]
    fn grounded_extraction_differentiates_project_histories() {
        let conn = benchmark_test_conn();
        let (project_a, project_b) = seed_two_project_histories(&conn);
        let (params_a, requirements_a, evidence_a) =
            extract_grounded_task_requirements(&conn, Some(project_a), None, None).unwrap();
        let (params_b, requirements_b, evidence_b) =
            extract_grounded_task_requirements(&conn, Some(project_b), None, None).unwrap();

        assert_ne!(params_a, params_b);
        assert_ne!(requirements_a, requirements_b);
        assert!(params_a.duplicate_boost);
        assert!(params_a.boundary_boost);
        assert!(!params_a.missing_field_boost);
        assert!(!params_a.falsy_boost);
        assert!(params_b.missing_field_boost);
        assert!(params_b.falsy_boost);
        assert!(!params_b.duplicate_boost);
        assert!(!params_b.boundary_boost);

        assert!(requirements_a
            .iter()
            .all(|req| req.matched_session_count == 2));
        assert!(requirements_a
            .iter()
            .all(|req| (req.prevalence_ratio - 1.0).abs() < 1e-9));
        assert!(requirements_a.iter().all(|req| req
            .evidence_refs
            .iter()
            .all(|r| r.starts_with("session:") || r.starts_with("task:"))));
        assert!(requirements_a
            .iter()
            .all(|req| !req.evidence_refs.iter().any(|r| r.contains("Deduplicate"))));

        assert!(evidence_a.iter().any(|line| line
            .contains("2 of 2 sessions (100.0%) involved duplicate-key/deduplication friction")));
        assert!(evidence_a.iter().any(|line| line
            .contains("2 of 2 sessions (100.0%) involved temporal/window-boundary friction")));
        assert!(evidence_a
            .iter()
            .any(|line| line.contains("session:api-sA1")));
        assert!(evidence_b
            .iter()
            .any(|line| line.contains("missing-field/schema-parse friction")));
        assert!(evidence_b
            .iter()
            .any(|line| line.contains("falsy/fallback override friction")));
        assert!(evidence_b
            .iter()
            .any(|line| line.contains("session:api-sB1")));
        assert!(evidence_a
            .iter()
            .all(|line| !line.contains("Preserve falsy")));
    }

    fn seed_event_corpus(total_sessions: usize, matching_sessions: usize) -> Connection {
        let conn = benchmark_test_conn();
        for idx in 0..total_sessions {
            let session_id = format!("corpus-{idx}");
            conn.execute(
                "INSERT INTO sessions (id, source_name, started_at, ended_at)
                 VALUES (?1, 'claude_code', '2026-02-01T10:00:00Z', '2026-02-01T11:00:00Z')",
                rusqlite::params![session_id],
            )
            .unwrap();
            let content = if idx < matching_sessions {
                "Fix duplicate key handling and deduplicate ids"
            } else {
                "Routine repository inspection"
            };
            conn.execute(
                "INSERT INTO events (session_id, seq, role, event_type, content, is_error)
                 VALUES (?1, 1, 'user', 'message', ?2, 0)",
                rusqlite::params![session_id, content],
            )
            .unwrap();
        }
        conn
    }

    #[test]
    fn grounded_extraction_enforces_recurring_thresholds() {
        let (low_params, low_reqs, _) =
            extract_grounded_task_requirements(&seed_event_corpus(22, 1), None, None, None)
                .unwrap();
        assert!(!low_params.duplicate_boost);
        assert!(low_reqs.is_empty());

        let (ok_params, ok_reqs, ok_evidence) =
            extract_grounded_task_requirements(&seed_event_corpus(22, 2), None, None, None)
                .unwrap();
        assert!(ok_params.duplicate_boost);
        assert_eq!(ok_reqs.len(), 1);
        assert_eq!(ok_reqs[0].matched_session_count, 2);
        assert!((ok_reqs[0].prevalence_ratio - 2.0 / 22.0).abs() < 1e-9);
        assert!(ok_evidence
            .iter()
            .any(|line| line.contains("2 of 22 sessions (9.1%)")));

        let (below_prevalence_params, below_prevalence_reqs, _) =
            extract_grounded_task_requirements(&seed_event_corpus(30, 2), None, None, None)
                .unwrap();
        assert!(!below_prevalence_params.duplicate_boost);
        assert!(below_prevalence_reqs.is_empty());

        let (small_params, small_reqs, _) =
            extract_grounded_task_requirements(&seed_event_corpus(4, 2), None, None, None).unwrap();
        assert!(small_params.duplicate_boost);
        assert_eq!(small_reqs.len(), 1);
    }
}

#[derive(Debug, Deserialize)]
pub struct LeaderboardQuery {
    pub benchmark_id: Option<i64>,
    pub objective: Option<String>,
    /// `matched` (default) restricts comparisons to the shared task
    /// intersection; `exploratory` counts every recorded attempt.
    pub mode: Option<String>,
}

async fn api_leaderboard(
    State(state): State<Arc<AppState>>,
    Query(q): Query<LeaderboardQuery>,
) -> Response {
    let mode = q.mode.as_deref().unwrap_or("matched");
    let conn = state.db.conn.lock().unwrap();
    match get_leaderboard_with_mode(&conn, q.benchmark_id, q.objective.as_deref(), mode) {
        Ok(response) => (StatusCode::OK, Json::<LeaderboardResponse>(response)).into_response(),
        Err(e) => err_response(StatusCode::BAD_REQUEST, e.to_string()),
    }
}
