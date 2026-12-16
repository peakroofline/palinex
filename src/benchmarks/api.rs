//! Axum sub-router and JSON contracts for Benchmark Studio and Live Arena.
//!
//! Integration: merge `benchmarks::api::routes()` into the application router
//! before `.with_state(state)`.

use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use std::sync::Arc;

use crate::inference::CancellationToken;
use crate::server::AppState;

use super::builder::{
    export_benchmark, generate_benchmark_from_session, generate_benchmark_nl, get_benchmark_detail,
    import_benchmark, list_benchmarks, validate_benchmark_tasks, ExportFormat,
};
use super::leaderboard::{get_leaderboard, LeaderboardResponse};
use super::runner::{
    cancel_run, get_run_detail, list_runs, start_arena_run, ArenaRun, ArenaRunDetail,
    FireworksArenaProvider, StartArenaRequest,
};
use super::schema::{
    Benchmark, BenchmarkDetail, FromSessionRequest, GenerateNlRequest, ImportBenchmarkResponse,
    ValidateBenchmarkResponse,
};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/benchmarks", get(api_list_benchmarks))
        .route("/api/benchmarks/generate-nl", post(api_generate_nl))
        .route("/api/benchmarks/from-session", post(api_from_session))
        .route("/api/benchmarks/import", post(api_import))
        .route("/api/benchmarks/{id}", get(api_get_benchmark))
        .route("/api/benchmarks/{id}/export", get(api_export_benchmark))
        .route(
            "/api/benchmarks/{id}/validate",
            post(api_validate_benchmark),
        )
        .route("/api/arena/runs", get(api_list_runs).post(api_start_run))
        .route("/api/arena/runs/{id}", get(api_get_run))
        .route("/api/arena/runs/{id}/cancel", post(api_cancel_run))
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
) -> Response {
    let conn = state.db.conn.lock().unwrap();
    match validate_benchmark_tasks(&conn, id) {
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

#[derive(Debug, Deserialize)]
pub struct LeaderboardQuery {
    pub benchmark_id: Option<i64>,
    pub objective: Option<String>,
}

async fn api_leaderboard(
    State(state): State<Arc<AppState>>,
    Query(q): Query<LeaderboardQuery>,
) -> Response {
    let conn = state.db.conn.lock().unwrap();
    match get_leaderboard(&conn, q.benchmark_id, q.objective.as_deref()) {
        Ok(response) => (StatusCode::OK, Json::<LeaderboardResponse>(response)).into_response(),
        Err(e) => err_response(StatusCode::BAD_REQUEST, e.to_string()),
    }
}
