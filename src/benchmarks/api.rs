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
use serde::Deserialize;
use std::sync::Arc;

use crate::inference::{CancellationToken, SemanticBackend};
use crate::server::{run_read_only, AppState};

use super::attribution::{get_harness_attribution, HarnessAttributionResponse};
use super::builder::{
    export_benchmark, generate_benchmark_from_session, generate_benchmark_nl, get_benchmark_detail,
    import_benchmark, list_benchmarks, validate_benchmark_tasks_with_options, ExportFormat,
};
use super::grounded::{audit_benchmark, list_audits, AuditRequest, BenchmarkTaskAudit};
use super::leaderboard::{get_leaderboard_with_mode, LeaderboardResponse};
use super::model_advisor::{compute_advisor, sync_aa_api_v2, ModelAdvisorResponse};
use super::runner::{
    cancel_run, get_ab_run_detail, get_run_detail, list_ab_runs, list_runs, start_ab_run,
    start_arena_run, AbRunError, ArenaRun, ArenaRunDetail, ContextAbRunDetail, ContextAbRunSummary,
    FireworksArenaProvider, StartArenaRequest,
};
use super::schema::{
    Benchmark, BenchmarkDetail, FromSessionRequest, GenerateNlRequest, ImportBenchmarkResponse,
    StartContextAbRequest, ValidateBenchmarkRequest, ValidateBenchmarkResponse,
};
use super::suite_builder::{generate_personalized_suite, PersonalizedSuiteRequest};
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
    if !state.fireworks.semantic_ready() {
        return Err(
            "Fireworks is not configured (FIREWORKS_API_KEY and FIREWORKS_MODEL required)"
                .to_string(),
        );
    }
    state
        .fireworks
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
    let backend = state.fireworks.clone();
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

fn table_exists(conn: &rusqlite::Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        rusqlite::params![name],
        |row| row.get::<_, i64>(0),
    )
    .map(|value| value != 0)
    .unwrap_or(false)
}

fn count_query(
    conn: &rusqlite::Connection,
    sql: &str,
    from: Option<&str>,
    to: Option<&str>,
) -> i64 {
    conn.query_row(sql, rusqlite::params![from, to], |row| row.get::<_, i64>(0))
        .unwrap_or(0)
}

/// Derive deterministic stress parameters and compact human-readable evidence
/// from aggregate SQL counts only. Raw transcript text is never returned.
fn derive_stress_params_and_evidence(
    conn: &rusqlite::Connection,
    from: Option<&str>,
    to: Option<&str>,
) -> anyhow::Result<(TemplateStressParams, Vec<String>)> {
    let has_sessions = table_exists(conn, "sessions");
    let has_events = table_exists(conn, "events") && has_sessions;
    let has_tool_calls = table_exists(conn, "tool_calls") && has_sessions;
    let has_tasks = table_exists(conn, "tasks");

    let event_period = "JOIN sessions s ON s.id = e.session_id
        WHERE (?1 IS NULL OR substr(COALESCE(s.started_at,''),1,10) >= ?1)
          AND (?2 IS NULL OR substr(COALESCE(s.started_at,''),1,10) <= ?2)";
    let tool_period = "JOIN sessions s ON s.id = tc.session_id
        WHERE (?1 IS NULL OR substr(COALESCE(s.started_at,''),1,10) >= ?1)
          AND (?2 IS NULL OR substr(COALESCE(s.started_at,''),1,10) <= ?2)";
    let task_period = "WHERE (?1 IS NULL OR substr(COALESCE(created_at,''),1,10) >= ?1)
          AND (?2 IS NULL OR substr(COALESCE(created_at,''),1,10) <= ?2)";

    let event_duplicate_groups = if has_events {
        count_query(
            conn,
            &format!(
                "SELECT COUNT(*) FROM (
                    SELECT e.session_id, e.content, COUNT(*) AS c
                    FROM events e {event_period}
                      AND e.content IS NOT NULL AND trim(e.content) != ''
                    GROUP BY e.session_id, e.content
                    HAVING c >= 2
                 )"
            ),
            from,
            to,
        )
    } else {
        0
    };
    let tool_duplicate_groups = if has_tool_calls {
        count_query(
            conn,
            &format!(
                "SELECT COUNT(*) FROM (
                    SELECT tc.session_id, tc.tool_name, COUNT(*) AS c
                    FROM tool_calls tc {tool_period}
                    GROUP BY tc.session_id, tc.tool_name
                    HAVING c >= 2
                 )"
            ),
            from,
            to,
        )
    } else {
        0
    };
    let duplicate_groups = event_duplicate_groups + tool_duplicate_groups;

    let missing_events = if has_events {
        count_query(
            conn,
            &format!(
                "SELECT COUNT(*) FROM events e {event_period}
                 AND (
                    e.content IS NULL OR trim(e.content) = ''
                    OR (e.event_type = 'tool_use' AND (e.tool_name IS NULL OR trim(e.tool_name) = ''))
                 )"
            ),
            from,
            to,
        )
    } else {
        0
    };
    let missing_tasks = if has_tasks {
        count_query(
            conn,
            &format!(
                "SELECT COUNT(*) FROM tasks {task_period}
                 AND (
                    objective IS NULL OR trim(objective) = ''
                    OR category IS NULL OR trim(category) = ''
                    OR complexity IS NULL OR trim(complexity) = ''
                 )"
            ),
            from,
            to,
        )
    } else {
        0
    };
    let missing_fields = missing_events + missing_tasks;

    let boundary_events = if has_events {
        count_query(
            conn,
            &format!(
                "SELECT COUNT(*) FROM events e {event_period}
                 AND (
                    e.is_error = 1
                    OR lower(COALESCE(e.content,'')) LIKE '%boundary%'
                    OR lower(COALESCE(e.content,'')) LIKE '%edge case%'
                    OR lower(COALESCE(e.content,'')) LIKE '%clamp%'
                 )"
            ),
            from,
            to,
        )
    } else {
        0
    };
    let boundary_tool_errors = if has_tool_calls {
        count_query(
            conn,
            &format!("SELECT COUNT(*) FROM tool_calls tc {tool_period} AND tc.is_error = 1"),
            from,
            to,
        )
    } else {
        0
    };
    let boundary_signals = boundary_events + boundary_tool_errors;

    let fallback_events = if has_events {
        count_query(
            conn,
            &format!(
                "SELECT COUNT(*) FROM events e {event_period}
                 AND (
                    lower(COALESCE(e.content,'')) LIKE '%fallback%'
                    OR lower(COALESCE(e.content,'')) LIKE '%config%'
                    OR lower(COALESCE(e.content,'')) LIKE '%falsy%'
                    OR lower(COALESCE(e.content,'')) LIKE '%default%'
                 )"
            ),
            from,
            to,
        )
    } else {
        0
    };
    let fallback_tasks = if has_tasks {
        count_query(
            conn,
            &format!(
                "SELECT COUNT(*) FROM tasks {task_period}
                 AND (
                    lower(COALESCE(objective,'')) LIKE '%fallback%'
                    OR lower(COALESCE(objective,'')) LIKE '%config%'
                    OR lower(COALESCE(objective,'')) LIKE '%falsy%'
                    OR lower(COALESCE(objective,'')) LIKE '%default%'
                 )"
            ),
            from,
            to,
        )
    } else {
        0
    };
    let fallback_signals = fallback_events + fallback_tasks;

    let stress = TemplateStressParams {
        duplicate_boost: duplicate_groups > 0,
        missing_field_boost: missing_fields > 0,
        boundary_boost: boundary_signals > 0,
        falsy_boost: fallback_signals > 0,
    };
    let mut evidence = Vec::new();
    if stress.duplicate_boost {
        evidence.push(format!(
            "Duplicate patterns detected in corpus ({duplicate_groups} repeated group(s)); duplicate-record stress boost enabled."
        ));
    }
    if stress.missing_field_boost {
        evidence.push(format!(
            "Missing or null fields detected in corpus ({missing_fields} record(s)); missing-field stress boost enabled."
        ));
    }
    if stress.boundary_boost {
        evidence.push(format!(
            "Boundary or error signals detected in corpus ({boundary_signals} signal(s)); boundary-condition stress boost enabled."
        ));
    }
    if stress.falsy_boost {
        evidence.push(format!(
            "Config-fallback or falsy default patterns detected in corpus ({fallback_signals} signal(s)); falsy-value stress boost enabled."
        ));
    }
    if evidence.is_empty() {
        evidence.push(
            "Corpus scan found no duplicate, missing-field, boundary, or config-fallback stress signals; baseline templates used."
                .to_string(),
        );
    }
    Ok((stress, evidence))
}

async fn api_generate_personalized(
    State(state): State<Arc<AppState>>,
    Json(mut req): Json<PersonalizedSuiteRequest>,
) -> Response {
    if req.use_fireworks_params && !state.fireworks.semantic_ready() {
        return err_response(
            StatusCode::BAD_REQUEST,
            "Fireworks is not configured (FIREWORKS_API_KEY and FIREWORKS_MODEL required)",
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
    if req.stress_params.is_none() || req.evidence_summary.is_none() {
        let period_from = req.period_from.clone();
        let period_to = req.period_to.clone();
        let derived = match run_read_only(state.db.clone(), move |conn| {
            derive_stress_params_and_evidence(conn, period_from.as_deref(), period_to.as_deref())
        })
        .await
        {
            Ok(derived) => derived,
            Err(e) => return err_response(StatusCode::INTERNAL_SERVER_ERROR, e),
        };
        let (derived_params, derived_evidence) = derived;
        if req.stress_params.is_none() {
            req.stress_params = Some(derived_params);
        }
        if req.evidence_summary.is_none() {
            req.evidence_summary = Some(derived_evidence);
        }
    }
    let model = state
        .fireworks
        .config
        .model
        .clone()
        .unwrap_or_else(|| "unconfigured".to_string());
    let backend: Option<&dyn SemanticBackend> = if state.fireworks.semantic_ready() {
        Some(&state.fireworks)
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
        .fireworks
        .config
        .model
        .clone()
        .unwrap_or_else(|| "unconfigured".to_string());
    let result = if state.fireworks.semantic_ready() {
        generate_benchmark_from_session(
            state.db.conn.clone(),
            Some(&state.fireworks),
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
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, content_type)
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
    let request: ValidateBenchmarkRequest = if body.is_empty() {
        ValidateBenchmarkRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(req) => req,
            Err(err) => {
                return err_response(
                    StatusCode::BAD_REQUEST,
                    format!("invalid validate request JSON: {err}"),
                )
            }
        }
    };
    let conn = state.db.conn.lock().unwrap();
    match validate_benchmark_tasks_with_options(&conn, id, request.run_execution_check) {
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
    let default_model = state
        .fireworks
        .config
        .model
        .clone()
        .unwrap_or_else(|| "deterministic-audit".to_string());
    let backend: Option<&dyn SemanticBackend> = if state.fireworks.semantic_ready() {
        Some(&state.fireworks)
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
    pub from: Option<String>,
    pub to: Option<String>,
    pub project_id: Option<i64>,
    pub min_sessions: Option<i64>,
}

async fn api_harness_attribution(
    State(state): State<Arc<AppState>>,
    Query(q): Query<HarnessAttributionQuery>,
) -> Response {
    match run_read_only(state.db.clone(), move |conn| {
        get_harness_attribution(
            conn,
            q.from.as_deref(),
            q.to.as_deref(),
            q.project_id,
            q.min_sessions.unwrap_or(2),
        )
    })
    .await
    {
        Ok(response) => {
            (StatusCode::OK, Json::<HarnessAttributionResponse>(response)).into_response()
        }
        Err(e) => err_response(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

async fn api_start_run(
    State(state): State<Arc<AppState>>,
    Json(req): Json<StartArenaRequest>,
) -> Response {
    if let Err(e) = fireworks_model(&state) {
        return err_response(StatusCode::BAD_REQUEST, e);
    }
    let provider = Arc::new(FireworksArenaProvider::new(state.fireworks.clone()));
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
    if let Err(e) = fireworks_model(&state) {
        return err_response(StatusCode::BAD_REQUEST, e);
    }
    let provider = Arc::new(FireworksArenaProvider::new(state.fireworks.clone()));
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
        Arc::new(AppState {
            db,
            fireworks,
            config: AppConfig::default(),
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
            Query(HarnessAttributionQuery {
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
