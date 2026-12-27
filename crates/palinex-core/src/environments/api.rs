//! Axum sub-router for the Environment Lab.
//!
//! Integration: merge `routes()` into the application router before
//! `.with_state(state)` in `src/server.rs`:
//! `.merge(crate::environments::routes())`

use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, patch, post},
    Json, Router,
};
use serde::Deserialize;
use std::sync::Arc;

use crate::inference::{CancellationToken, SemanticBackend};
use crate::server::AppState;

use super::backend::backends_status;
use super::discovery::{
    discover_candidates_from_snapshot, get_environment, get_environment_detail, list_environments,
    load_discovery_snapshot, summarize_candidates, summarize_inventory, upsert_candidates,
    DiscoveryResponse,
};
use super::executor::{
    list_verifications, persist_fail_to_pass, persist_mined_git_episode, prepare_fail_to_pass,
    prepare_mined_git_episode, MineGitRequest, VerifyGateRequest,
};
use super::reconstruct::{
    evaluate_preflight, export_manifest, load_preflight_inputs, persist_preflight,
    update_environment, PreflightRequest, UpdateEnvironmentRequest,
};
use super::{now_rfc3339, EnvironmentInventoryResponse, EnvironmentSummary};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/environments", get(api_list_environments))
        .route("/api/environments/discover", post(api_discover))
        .route("/api/environments/backends", get(api_backends))
        .route("/api/environments/{id}", get(api_get_environment))
        .route("/api/environments/{id}", patch(api_patch_environment))
        .route("/api/environments/{id}/preflight", post(api_preflight))
        .route("/api/environments/{id}/mine-git", post(api_mine_git))
        .route("/api/environments/{id}/verify-gate", post(api_verify_gate))
        .route(
            "/api/environments/{id}/verifications",
            get(api_verifications),
        )
        .route(
            "/api/environments/{id}/compile-benchmark",
            post(api_compile_benchmark),
        )
        .route("/api/environments/{id}/export", get(api_export))
}

fn error_response(status: StatusCode, message: impl Into<String>) -> axum::response::Response {
    (
        status,
        Json(serde_json::json!({
            "error": message.into()
        })),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
pub struct EnvironmentListQuery {
    pub status: Option<String>,
}

async fn api_list_environments(
    State(state): State<Arc<AppState>>,
    Query(query): Query<EnvironmentListQuery>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    let all = match list_environments(&conn, None) {
        Ok(rows) => rows,
        Err(err) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    };
    let summary: EnvironmentSummary = summarize_inventory(&all);
    let environments = if query
        .status
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some()
    {
        match list_environments(&conn, query.status.as_deref()) {
            Ok(rows) => rows,
            Err(err) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        }
    } else {
        all
    };
    (
        StatusCode::OK,
        Json(EnvironmentInventoryResponse {
            summary,
            environments,
        }),
    )
        .into_response()
}

async fn api_backends() -> impl IntoResponse {
    (StatusCode::OK, Json(backends_status())).into_response()
}

async fn api_discover(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    // Phase 1 (DB read): hold the lock only for the snapshot queries.
    let snapshot = {
        let conn = state.db.conn.lock().unwrap();
        match load_discovery_snapshot(&conn) {
            Ok(snapshot) => snapshot,
            Err(err) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        }
    };
    // Phase 2 (git probes): run read-only git discovery without the lock so
    // `Command::new("git")` never blocks /api/status or /api/sessions.
    let candidates = match tokio::task::spawn_blocking(move || {
        discover_candidates_from_snapshot(snapshot)
    })
    .await
    {
        Ok(Ok(candidates)) => candidates,
        Ok(Err(err)) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        Err(err) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("discovery task failed: {err}"),
            )
        }
    };
    let summary = summarize_candidates(&candidates);
    // Phase 3 (DB upsert): re-acquire the lock only for writes.
    let upserted = {
        let conn = state.db.conn.lock().unwrap();
        match upsert_candidates(&conn, &candidates) {
            Ok(upserted) => upserted,
            Err(err) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        }
    };
    (
        StatusCode::OK,
        Json(DiscoveryResponse {
            summary,
            candidates,
            upserted,
            generated_at: now_rfc3339(),
        }),
    )
        .into_response()
}

async fn api_get_environment(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match get_environment_detail(&conn, id) {
        Ok(Some(detail)) => (StatusCode::OK, Json(detail)).into_response(),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "Environment not found"),
        Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn api_patch_environment(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Json(request): Json<UpdateEnvironmentRequest>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match update_environment(&conn, id, &request) {
        Ok(Some(record)) => (StatusCode::OK, Json(record)).into_response(),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "Environment not found"),
        Err(err) => {
            let message = err.to_string();
            if message.contains("invalid status")
                || message.contains("verified status can only be granted")
            {
                error_response(StatusCode::BAD_REQUEST, message)
            } else {
                error_response(StatusCode::INTERNAL_SERVER_ERROR, message)
            }
        }
    }
}

async fn api_preflight(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    body: Bytes,
) -> impl IntoResponse {
    let request: PreflightRequest = if body.is_empty() {
        PreflightRequest::default()
    } else {
        match serde_json::from_slice::<PreflightRequest>(&body) {
            Ok(request) => request,
            Err(err) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    format!("invalid preflight request JSON: {err}"),
                )
            }
        }
    };
    // Phase 1 (short DB read): load the environment and request overrides.
    let inputs = {
        let conn = state.db.conn.lock().unwrap();
        match load_preflight_inputs(&conn, id, &request) {
            Ok(Some(inputs)) => inputs,
            Ok(None) => return error_response(StatusCode::NOT_FOUND, "Environment not found"),
            Err(err) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        }
    };
    // Phase 2 (probes): git commit and Docker daemon checks run without the lock.
    let evaluation = match tokio::task::spawn_blocking(move || evaluate_preflight(inputs)).await {
        Ok(evaluation) => evaluation,
        Err(err) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("preflight task failed: {err}"),
            )
        }
    };
    // Phase 3 (short DB write): persist evaluated preflight state.
    let result = {
        let conn = state.db.conn.lock().unwrap();
        match persist_preflight(&conn, evaluation) {
            Ok(result) => result,
            Err(err) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        }
    };
    (StatusCode::OK, Json(result)).into_response()
}

async fn api_mine_git(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    body: Bytes,
) -> impl IntoResponse {
    let request: MineGitRequest = if body.is_empty() {
        MineGitRequest::default()
    } else {
        match serde_json::from_slice::<MineGitRequest>(&body) {
            Ok(req) => req,
            Err(err) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    format!("invalid mine-git request JSON: {err}"),
                )
            }
        }
    };
    // Phase 1 (short DB read): load the environment record.
    let env = {
        let conn = state.db.conn.lock().unwrap();
        match get_environment(&conn, id) {
            Ok(Some(env)) => env,
            Ok(None) => {
                return error_response(StatusCode::NOT_FOUND, format!("environment {id} not found"))
            }
            Err(err) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        }
    };
    // Phase 2 (git mining): resolve commits, diff, and context without the lock.
    let prepared = match tokio::task::spawn_blocking(move || {
        prepare_mined_git_episode(&env, &request)
    })
    .await
    {
        Ok(Ok(prepared)) => prepared,
        Ok(Err(err)) => {
            let message = err.to_string();
            if message.contains("no_end_commit_in_window") {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": message,
                        "code": "no_end_commit_in_window"
                    })),
                )
                    .into_response();
            }
            let status = if message.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            return error_response(status, message);
        }
        Err(err) => {
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("mine-git task failed: {err}"),
            )
        }
    };
    // Phase 3 (short DB write): persist mined patches and refresh checklist.
    let episode = {
        let conn = state.db.conn.lock().unwrap();
        match persist_mined_git_episode(&conn, prepared) {
            Ok(episode) => episode,
            Err(err) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        }
    };
    (StatusCode::OK, Json(episode)).into_response()
}

async fn api_verify_gate(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    body: Bytes,
) -> impl IntoResponse {
    let request: VerifyGateRequest = if body.is_empty() {
        VerifyGateRequest::default()
    } else {
        match serde_json::from_slice::<VerifyGateRequest>(&body) {
            Ok(req) => req,
            Err(err) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    format!("invalid verify-gate request JSON: {err}"),
                )
            }
        }
    };
    if !request.confirm_execution {
        return error_response(
            StatusCode::BAD_REQUEST,
            "confirm_execution must be true to run isolated worktree verification",
        );
    }
    // Phase 1 (short DB read): load the environment record.
    let env = {
        let conn = state.db.conn.lock().unwrap();
        match get_environment(&conn, id) {
            Ok(Some(env)) => env,
            Ok(None) => {
                return error_response(StatusCode::NOT_FOUND, format!("environment {id} not found"))
            }
            Err(err) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        }
    };
    // Phase 2 (isolated worktree execution): run fail-before and pass-after
    // verify commands without holding the database lock.
    let prepared =
        match tokio::task::spawn_blocking(move || prepare_fail_to_pass(&env, &request)).await {
            Ok(Ok(prepared)) => prepared,
            Ok(Err(err)) => {
                let message = err.to_string();
                let status = if message.contains("not found") {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::BAD_REQUEST
                };
                return error_response(status, message);
            }
            Err(err) => {
                return error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("verify-gate task failed: {err}"),
                )
            }
        };
    // Phase 3 (short DB write): persist the verification proof.
    let result = {
        let conn = state.db.conn.lock().unwrap();
        match persist_fail_to_pass(&conn, prepared) {
            Ok(result) => result,
            Err(err) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        }
    };
    (StatusCode::OK, Json(result)).into_response()
}

async fn api_verifications(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match get_environment(&conn, id) {
        Ok(Some(_)) => {}
        Ok(None) => return error_response(StatusCode::NOT_FOUND, "Environment not found"),
        Err(err) => return error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
    match list_verifications(&conn, id) {
        Ok(rows) => (StatusCode::OK, Json(rows)).into_response(),
        Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn api_compile_benchmark(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    body: Bytes,
) -> impl IntoResponse {
    let request: crate::benchmarks::grounded::CompileBenchmarkRequest = if body.is_empty() {
        Default::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(req) => req,
            Err(err) => {
                return error_response(
                    StatusCode::BAD_REQUEST,
                    format!("invalid compile-benchmark request JSON: {err}"),
                )
            }
        }
    };
    let model = state
        .fireworks()
        .config
        .model
        .clone()
        .unwrap_or_else(|| "unconfigured".to_string());
    let fireworks = state.fireworks();
    let backend: Option<&dyn SemanticBackend> = if fireworks.semantic_ready() && !request.dry_run {
        Some(&fireworks)
    } else {
        None
    };
    match crate::benchmarks::grounded::compile_benchmark_from_environment_with_context(
        state.db.conn.clone(),
        backend,
        &model,
        id,
        request.dry_run,
        request.context_mode.as_deref(),
        &CancellationToken::new(),
    )
    .await
    {
        Ok(detail) => (StatusCode::OK, Json(detail)).into_response(),
        Err(err) => {
            let message = err.to_string();
            let status = if message.contains("not found") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            error_response(status, message)
        }
    }
}

async fn api_export(State(state): State<Arc<AppState>>, Path(id): Path<i64>) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match export_manifest(&conn, id) {
        Ok(Some(manifest)) => (StatusCode::OK, Json(manifest)).into_response(),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "Environment not found"),
        Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}
