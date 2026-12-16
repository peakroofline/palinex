use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use std::sync::Arc;

use crate::adapters::run_full_scan;
use crate::analytics;
use crate::assets::serve_static;
use crate::config::AppConfig;
use crate::database::Database;
use crate::inference::FireworksClient;

#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    pub fireworks: FireworksClient,
    pub config: AppConfig,
}

#[derive(Debug, Deserialize)]
pub struct SessionsQuery {
    pub source: Option<String>,
    pub project_id: Option<i64>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct OverviewQuery {
    pub from: Option<String>,
    pub to: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SessionDetailQuery {
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    pub q: String,
    pub limit: Option<i64>,
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/status", get(api_status))
        .route("/api/overview", get(api_overview))
        .route("/api/projects", get(api_projects))
        .route("/api/sessions", get(api_sessions))
        .route("/api/sessions/{id}", get(api_session_detail))
        .route("/api/search", get(api_search))
        .route("/api/scan", post(api_scan))
        .fallback(serve_static)
        .with_state(state)
}

async fn api_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    let db_path = state.db.path.to_string_lossy().to_string();
    match analytics::get_status(&conn, &db_path, state.fireworks.is_configured()) {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_overview(
    State(state): State<Arc<AppState>>,
    Query(q): Query<OverviewQuery>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match analytics::get_overview_range(&conn, q.from.as_deref(), q.to.as_deref()) {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_projects(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match analytics::list_projects(&conn, 100) {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_sessions(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SessionsQuery>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let offset = q.offset.unwrap_or(0).max(0);
    match analytics::list_sessions_page(&conn, q.source.as_deref(), q.project_id, limit, offset) {
        Ok((v, has_more)) => {
            let mut headers = HeaderMap::new();
            headers.insert(
                "x-palinex-has-more",
                HeaderValue::from_static(if has_more { "true" } else { "false" }),
            );
            (StatusCode::OK, headers, Json(v)).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_session_detail(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<SessionDetailQuery>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    let limit = q.limit.unwrap_or(500).clamp(1, 1000);
    let offset = q.offset.unwrap_or(0).max(0);
    match analytics::get_session_detail_paginated(&conn, &id, limit, offset) {
        Ok(Some(v)) => (StatusCode::OK, Json(v)).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "Session not found").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_search(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SearchQuery>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    let limit = q.limit.unwrap_or(40).clamp(1, 100);
    match analytics::search_events(&conn, &q.q, limit) {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_scan(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let mut conn = state.db.conn.lock().unwrap();
    match run_full_scan(&mut conn, &state.config) {
        Ok(summary) => (StatusCode::OK, Json(summary)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}
