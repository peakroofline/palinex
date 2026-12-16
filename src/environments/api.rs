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

use crate::server::AppState;

use super::discovery::{
    discover_and_upsert, get_environment_detail, list_environments, summarize_inventory,
};
use super::reconstruct::{
    export_manifest, run_preflight, update_environment, PreflightRequest, UpdateEnvironmentRequest,
};
use super::{EnvironmentInventoryResponse, EnvironmentSummary};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/environments", get(api_list_environments))
        .route("/api/environments/discover", post(api_discover))
        .route("/api/environments/{id}", get(api_get_environment))
        .route("/api/environments/{id}", patch(api_patch_environment))
        .route("/api/environments/{id}/preflight", post(api_preflight))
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

async fn api_discover(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match discover_and_upsert(&conn) {
        Ok(response) => (StatusCode::OK, Json(response)).into_response(),
        Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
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
            if message.contains("invalid status") {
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
    let conn = state.db.conn.lock().unwrap();
    match run_preflight(&conn, id, &request) {
        Ok(Some(result)) => (StatusCode::OK, Json(result)).into_response(),
        Ok(None) => error_response(StatusCode::NOT_FOUND, "Environment not found"),
        Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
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
