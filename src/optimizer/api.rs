//! Axum sub-router for optimizer context analysis and artifact workflows.

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::redaction::RedactionReport;
use crate::server::AppState;

use super::apply::{apply_artifact, revert_artifact, ApplyError};
use super::context::analyze_project;
use super::generator::{
    generate_artifact, get_artifact_links, list_artifacts, load_artifact, ArtifactListFilter,
    ArtifactRecord, GenerateArtifactRequest,
};
use super::{ArtifactEvidenceLink, ArtifactType, EvidenceBundle, GenerationInfo, TokenBudget};

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/optimizer/projects/{project_id}",
            get(api_project_analysis),
        )
        .route("/api/optimizer/generate", post(api_generate_artifact))
        .route("/api/optimizer/artifacts", get(api_list_artifacts))
        .route("/api/optimizer/artifacts/{id}", get(api_get_artifact))
        .route(
            "/api/optimizer/artifacts/{id}/apply",
            post(api_apply_artifact),
        )
        .route(
            "/api/optimizer/artifacts/{id}/revert",
            post(api_revert_artifact),
        )
}

fn error_response(status: StatusCode, message: impl Into<String>) -> axum::response::Response {
    (status, Json(serde_json::json!({"error": message.into()}))).into_response()
}

fn apply_error_response(err: ApplyError) -> axum::response::Response {
    let status = match err {
        ApplyError::NotFound(_) => StatusCode::NOT_FOUND,
        ApplyError::Conflict(_) => StatusCode::CONFLICT,
        ApplyError::InvalidPath(_) | ApplyError::InvalidState(_) => StatusCode::BAD_REQUEST,
        ApplyError::Io(_) | ApplyError::Db(_) | ApplyError::Other(_) => {
            StatusCode::INTERNAL_SERVER_ERROR
        }
    };
    error_response(status, err.to_string())
}

fn anyhow_error_status(message: &str) -> StatusCode {
    let lower = message.to_ascii_lowercase();
    if lower.contains("not found") {
        StatusCode::NOT_FOUND
    } else if lower.contains("invalid path") || lower.contains("unsafe segment") {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

#[derive(Debug, Serialize)]
pub struct ArtifactDetailResponse {
    pub id: i64,
    pub project_id: Option<i64>,
    pub artifact_type: String,
    pub target_path: String,
    pub title: String,
    pub content: String,
    pub previous_content: Option<String>,
    pub diff_text: String,
    pub token_estimate: i64,
    pub status: String,
    pub created_at: String,
    pub applied_at: Option<String>,
    pub evidence: EvidenceBundle,
    pub redaction: RedactionReport,
    pub generation: GenerationInfo,
    pub links: Vec<ArtifactEvidenceLink>,
}

fn detail_from_record(
    record: ArtifactRecord,
    links: Vec<ArtifactEvidenceLink>,
) -> ArtifactDetailResponse {
    let document = record.evidence_document;
    ArtifactDetailResponse {
        id: record.id,
        project_id: record.project_id,
        artifact_type: record.artifact_type,
        target_path: record.target_path,
        title: record.title,
        content: record.content,
        previous_content: record.previous_content,
        diff_text: record.diff_text,
        token_estimate: record.token_estimate,
        status: record.status,
        created_at: record.created_at,
        applied_at: record.applied_at,
        evidence: document.evidence,
        redaction: document.redaction,
        generation: document.generation,
        links,
    }
}

async fn api_project_analysis(
    State(state): State<Arc<AppState>>,
    Path(project_id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match analyze_project(&conn, project_id) {
        Ok(analysis) => (StatusCode::OK, Json(analysis)).into_response(),
        Err(err) => {
            let message = err.to_string();
            error_response(anyhow_error_status(&message), message)
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct GenerateArtifactApiRequest {
    pub project_id: i64,
    pub artifact_type: String,
    #[serde(default, alias = "budget")]
    pub token_budget: Option<String>,
    #[serde(default)]
    pub target_path: Option<String>,
    /// Explicit client-requested dry run. When omitted, cloud generation
    /// requires explicit consent via `allow_cloud: true`.
    #[serde(default)]
    pub dry_run: Option<bool>,
    /// Explicit consent to send private project evidence to the cloud provider.
    /// `Some(false)` always forces a dry run.
    #[serde(default)]
    pub allow_cloud: Option<bool>,
}

async fn api_generate_artifact(
    State(state): State<Arc<AppState>>,
    Json(body): Json<GenerateArtifactApiRequest>,
) -> impl IntoResponse {
    let Some(artifact_type) = ArtifactType::parse(&body.artifact_type) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            format!(
                "unsupported artifact_type '{}'; expected agents_md, repo_map, troubleshooting_md, or handoff_md",
                body.artifact_type
            ),
        );
    };
    let budget = match body.token_budget.as_deref() {
        None => TokenBudget::Standard,
        Some(raw) => {
            match TokenBudget::parse(raw) {
                Some(budget) => budget,
                None => {
                    return error_response(
                    StatusCode::BAD_REQUEST,
                    format!("unsupported token_budget '{raw}'; expected compact, standard, or detailed"),
                );
                }
            }
        }
    };
    // Explicit outbound privacy consent: `allow_cloud: false` always forces a
    // dry run, and omitting both flags defaults to a dry run so private
    // evidence is never sent to the cloud provider without opt-in.
    let dry_run = match (body.allow_cloud, body.dry_run) {
        (Some(false), _) => true,
        (Some(true), Some(dry_run)) => dry_run,
        (Some(true), None) => false,
        (None, Some(dry_run)) => dry_run,
        (None, None) => true,
    };
    let req = GenerateArtifactRequest {
        project_id: body.project_id,
        artifact_type,
        token_budget: budget,
        target_path: body.target_path,
        dry_run,
    };
    let fireworks = state.fireworks();
    match generate_artifact(state.db.conn.clone(), &fireworks, req).await {
        Ok(record) => {
            let links = {
                let conn = state.db.conn.lock().unwrap();
                get_artifact_links(&conn, record.id).unwrap_or_default()
            };
            (StatusCode::CREATED, Json(detail_from_record(record, links))).into_response()
        }
        Err(err) => {
            let message = err.to_string();
            error_response(anyhow_error_status(&message), message)
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ArtifactsQuery {
    pub project_id: Option<i64>,
    pub artifact_type: Option<String>,
    pub status: Option<String>,
    pub limit: Option<i64>,
}

async fn api_list_artifacts(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ArtifactsQuery>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    let filter = ArtifactListFilter {
        project_id: q.project_id,
        artifact_type: q.artifact_type,
        status: q.status,
        limit: q.limit,
    };
    match list_artifacts(&conn, &filter) {
        Ok(items) => (StatusCode::OK, Json(items)).into_response(),
        Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

async fn api_get_artifact(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match load_artifact(&conn, id) {
        Ok(Some(record)) => match get_artifact_links(&conn, id) {
            Ok(links) => (StatusCode::OK, Json(detail_from_record(record, links))).into_response(),
            Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
        },
        Ok(None) => error_response(StatusCode::NOT_FOUND, format!("artifact {id} not found")),
        Err(err) => error_response(StatusCode::INTERNAL_SERVER_ERROR, err.to_string()),
    }
}

fn load_detail_after_mutation(
    conn: &rusqlite::Connection,
    id: i64,
) -> Result<ArtifactDetailResponse, ApplyError> {
    let record = load_artifact(conn, id)
        .map_err(|e| ApplyError::Other(e.to_string()))?
        .ok_or_else(|| ApplyError::NotFound(format!("artifact {id} not found")))?;
    let links = get_artifact_links(conn, id).map_err(|e| ApplyError::Other(e.to_string()))?;
    Ok(detail_from_record(record, links))
}

async fn api_apply_artifact(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match apply_artifact(&conn, id) {
        Ok(()) => match load_detail_after_mutation(&conn, id) {
            Ok(detail) => (StatusCode::OK, Json(detail)).into_response(),
            Err(err) => apply_error_response(err),
        },
        Err(err) => apply_error_response(err),
    }
}

async fn api_revert_artifact(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match revert_artifact(&conn, id) {
        Ok(()) => match load_detail_after_mutation(&conn, id) {
            Ok(detail) => (StatusCode::OK, Json(detail)).into_response(),
            Err(err) => apply_error_response(err),
        },
        Err(err) => apply_error_response(err),
    }
}
