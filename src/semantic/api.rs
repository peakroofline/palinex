//! Axum route handlers and JSON contracts for the semantic intelligence
//! backend. Integration: merge `routes()` into the application router before
//! `.with_state(state)`.

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::inference::{CancellationToken, SemanticBackend};
use crate::server::AppState;
use crate::tasks::{
    extract_tasks, get_task, load_tasks, persist_tasks, TaskExtractionOptions, TaskFilter,
};

use super::config::SemanticConfig;
use super::cross_task::{aggregate_semantic_findings, get_semantic_findings};
use super::demo::run_synthetic_demo;
use super::pipeline::{
    get_job_progress, list_jobs, outbound_preview_for_task, preview_analysis, request_cancel_job,
    resume_job, retry_failed_job, start_analysis_job, start_reanalyze_tasks, AnalysisRequest,
};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/semantic/status", get(api_semantic_status))
        .route("/api/semantic/preview", post(api_semantic_preview))
        .route("/api/semantic/tasks", get(api_semantic_tasks))
        .route(
            "/api/semantic/tasks/rebuild",
            post(api_semantic_tasks_rebuild),
        )
        .route(
            "/api/semantic/tasks/reanalyze",
            post(api_semantic_tasks_reanalyze),
        )
        .route(
            "/api/semantic/tasks/{task_key}",
            get(api_semantic_task_detail),
        )
        .route(
            "/api/semantic/tasks/{task_key}/preview",
            get(api_semantic_task_preview),
        )
        .route(
            "/api/semantic/jobs",
            get(api_semantic_jobs).post(api_semantic_create_job),
        )
        .route("/api/semantic/jobs/{job_id}", get(api_semantic_job_detail))
        .route(
            "/api/semantic/jobs/{job_id}/cancel",
            post(api_semantic_job_cancel),
        )
        .route(
            "/api/semantic/jobs/{job_id}/resume",
            post(api_semantic_job_resume),
        )
        .route(
            "/api/semantic/jobs/{job_id}/retry",
            post(api_semantic_job_retry),
        )
        .route("/api/semantic/findings", get(api_semantic_findings))
        .route(
            "/api/semantic/findings/aggregate",
            post(api_semantic_findings_aggregate),
        )
        .route("/api/semantic/demo", post(api_semantic_demo))
}

fn semantic_config(state: &AppState) -> SemanticConfig {
    let mut config = SemanticConfig::from_env();
    config.inference = state.fireworks.config.clone();
    config
}

fn error_response(status: StatusCode, message: impl Into<String>) -> axum::response::Response {
    (status, Json(serde_json::json!({"error": message.into()}))).into_response()
}

#[derive(Debug, Serialize)]
pub struct SemanticStatusResponse {
    pub fireworks_configured: bool,
    pub model: String,
    pub pricing_configured: bool,
    pub budget_usd: Option<f64>,
    pub concurrency: usize,
    pub timeout_secs: u64,
    pub max_retries: usize,
    pub allow_high_risk_submission: bool,
    pub tasks_total: i64,
    pub tasks_analyzed: i64,
    pub jobs_total: i64,
    pub findings_total: i64,
}

async fn api_semantic_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let config = semantic_config(&state);
    let conn = state.db.conn.lock().unwrap();
    let tasks_total: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE task_key IS NOT NULL",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let tasks_analyzed: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tasks WHERE task_key IS NOT NULL AND semantic_status='completed'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let jobs_total: i64 = conn
        .query_row("SELECT COUNT(*) FROM semantic_jobs", [], |r| r.get(0))
        .unwrap_or(0);
    let findings_total: i64 = conn
        .query_row("SELECT COUNT(*) FROM semantic_findings", [], |r| r.get(0))
        .unwrap_or(0);
    Json(SemanticStatusResponse {
        fireworks_configured: state.fireworks.is_configured(),
        model: config.model_display(),
        pricing_configured: config.pricing_configured(),
        budget_usd: config.budget_usd(),
        concurrency: config.inference.concurrency,
        timeout_secs: config.inference.timeout_secs,
        max_retries: config.inference.max_retries,
        allow_high_risk_submission: config.inference.allow_high_risk_submission,
        tasks_total,
        tasks_analyzed,
        jobs_total,
        findings_total,
    })
}

async fn api_semantic_preview(
    State(state): State<Arc<AppState>>,
    Json(request): Json<AnalysisRequest>,
) -> impl IntoResponse {
    let config = semantic_config(&state);
    let conn = state.db.conn.lock().unwrap();
    match preview_analysis(&conn, &request, &config) {
        Ok(preview) => (StatusCode::OK, Json(preview)).into_response(),
        Err(e) => error_response(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct TaskListQuery {
    pub source: Option<String>,
    pub project_id: Option<i64>,
    pub session_id: Option<String>,
    pub semantic_status: Option<String>,
    pub limit: Option<i64>,
}

async fn api_semantic_tasks(
    State(state): State<Arc<AppState>>,
    Query(q): Query<TaskListQuery>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    let filter = TaskFilter {
        task_key: None,
        session_id: q.session_id,
        project_id: q.project_id,
        source: q.source,
        from: None,
        to: None,
        semantic_status: q.semantic_status,
    };
    match load_tasks(&conn, Some(&filter)) {
        Ok(mut tasks) => {
            let limit = q.limit.unwrap_or(200).clamp(1, 1000) as usize;
            tasks.truncate(limit);
            (StatusCode::OK, Json(tasks)).into_response()
        }
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_semantic_task_detail(
    State(state): State<Arc<AppState>>,
    Path(task_key): Path<String>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match get_task(&conn, &task_key) {
        Ok(Some(task)) => (StatusCode::OK, Json(task)).into_response(),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "task not found"),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_semantic_task_preview(
    State(state): State<Arc<AppState>>,
    Path(task_key): Path<String>,
) -> impl IntoResponse {
    let config = semantic_config(&state);
    let conn = state.db.conn.lock().unwrap();
    match outbound_preview_for_task(&conn, &task_key, &config) {
        Ok(Some(preview)) => (StatusCode::OK, Json(preview)).into_response(),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "task not found"),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_semantic_tasks_rebuild(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match extract_tasks(&conn, &TaskExtractionOptions::default()) {
        Ok(tasks) => match persist_tasks(&conn, &tasks) {
            Ok(summary) => (
                StatusCode::OK,
                Json(serde_json::json!({
                    "extracted_tasks": tasks.len(),
                    "summary": summary,
                })),
            )
                .into_response(),
            Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
        },
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct ReanalyzeRequest {
    pub task_keys: Vec<String>,
}

async fn api_semantic_tasks_reanalyze(
    State(state): State<Arc<AppState>>,
    Json(req): Json<ReanalyzeRequest>,
) -> impl IntoResponse {
    let config = semantic_config(&state);
    if !state.fireworks.semantic_ready() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Fireworks is not configured (FIREWORKS_API_KEY and FIREWORKS_MODEL required)",
        );
    }
    let backend: Arc<dyn SemanticBackend> = Arc::new(state.fireworks.clone());
    match start_reanalyze_tasks(
        state.db.conn.clone(),
        backend,
        req.task_keys,
        config,
        CancellationToken::new(),
    )
    .await
    {
        Ok(job_id) => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({"job_id": job_id, "status": "accepted"})),
        )
            .into_response(),
        Err(e) => error_response(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

async fn api_semantic_jobs(
    State(state): State<Arc<AppState>>,
    Query(q): Query<JobsQuery>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match list_jobs(&conn, q.limit.unwrap_or(25)) {
        Ok(jobs) => (StatusCode::OK, Json(jobs)).into_response(),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub struct JobsQuery {
    pub limit: Option<i64>,
}

async fn api_semantic_create_job(
    State(state): State<Arc<AppState>>,
    Json(request): Json<AnalysisRequest>,
) -> impl IntoResponse {
    if request.preview {
        return error_response(
            StatusCode::BAD_REQUEST,
            "preview requests must use POST /api/semantic/preview",
        );
    }
    if !state.fireworks.semantic_ready() {
        return error_response(
            StatusCode::BAD_REQUEST,
            "Fireworks is not configured (FIREWORKS_API_KEY and FIREWORKS_MODEL required). Preview, task inventory and /api/semantic/demo remain available.",
        );
    }
    let config = semantic_config(&state);
    let backend: Arc<dyn SemanticBackend> = Arc::new(state.fireworks.clone());
    match start_analysis_job(
        state.db.conn.clone(),
        backend,
        request,
        config,
        CancellationToken::new(),
    )
    .await
    {
        Ok(job_id) => (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({"job_id": job_id, "status": "accepted"})),
        )
            .into_response(),
        Err(e) => error_response(StatusCode::BAD_REQUEST, e.to_string()),
    }
}

async fn api_semantic_job_detail(
    State(state): State<Arc<AppState>>,
    Path(job_id): Path<String>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match get_job_progress(&conn, &job_id) {
        Ok(Some(job)) => (StatusCode::OK, Json(job)).into_response(),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "job not found"),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_semantic_job_cancel(
    State(state): State<Arc<AppState>>,
    Path(job_id): Path<String>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match request_cancel_job(&conn, &job_id) {
        Ok(cancelled) => (
            StatusCode::OK,
            Json(serde_json::json!({"job_id": job_id, "cancel_requested": cancelled})),
        )
            .into_response(),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_semantic_job_resume(
    State(state): State<Arc<AppState>>,
    Path(job_id): Path<String>,
) -> impl IntoResponse {
    if !state.fireworks.semantic_ready() {
        return error_response(StatusCode::BAD_REQUEST, "Fireworks is not configured");
    }
    let config = semantic_config(&state);
    let backend: Arc<dyn SemanticBackend> = Arc::new(state.fireworks.clone());
    let db = state.db.conn.clone();
    let jid = job_id.clone();
    tokio::spawn(async move {
        let _ = resume_job(db, backend, &jid, config, CancellationToken::new()).await;
    });
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({"job_id": job_id, "status": "resuming"})),
    )
        .into_response()
}

async fn api_semantic_job_retry(
    State(state): State<Arc<AppState>>,
    Path(job_id): Path<String>,
) -> impl IntoResponse {
    if !state.fireworks.semantic_ready() {
        return error_response(StatusCode::BAD_REQUEST, "Fireworks is not configured");
    }
    let config = semantic_config(&state);
    let backend: Arc<dyn SemanticBackend> = Arc::new(state.fireworks.clone());
    let db = state.db.conn.clone();
    let jid = job_id.clone();
    tokio::spawn(async move {
        let _ = retry_failed_job(db, backend, &jid, config, CancellationToken::new()).await;
    });
    (
        StatusCode::ACCEPTED,
        Json(serde_json::json!({"job_id": job_id, "status": "retrying_failed"})),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
pub struct FindingsQuery {
    pub finding_type: Option<String>,
    pub classification: Option<String>,
    pub config_hash: Option<String>,
}

async fn api_semantic_findings(
    State(state): State<Arc<AppState>>,
    Query(q): Query<FindingsQuery>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match get_semantic_findings(
        &conn,
        q.finding_type.as_deref(),
        q.classification.as_deref(),
        q.config_hash.as_deref(),
    ) {
        Ok(findings) => (StatusCode::OK, Json(findings)).into_response(),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_semantic_findings_aggregate(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let config = semantic_config(&state);
    let config_hash = config.config_hash();
    let conn = state.db.conn.lock().unwrap();
    match aggregate_semantic_findings(&conn, &config_hash) {
        Ok(findings) => (
            StatusCode::OK,
            Json(serde_json::json!({
                "config_hash": config_hash,
                "findings": findings,
            })),
        )
            .into_response(),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

async fn api_semantic_demo() -> impl IntoResponse {
    match run_synthetic_demo().await {
        Ok(output) => (StatusCode::OK, Json(output)).into_response(),
        Err(e) => error_response(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}
