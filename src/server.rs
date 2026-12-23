use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, Mutex, RwLock};

use crate::activity;
use crate::adapters::{recompute_project_attributions, run_full_scan};
use crate::analytics;
use crate::assets::serve_static;
use crate::benchmarks;
use crate::cli::recall::run_recall;
use crate::config::AppConfig;
use crate::context_retrieval;
use crate::database::Database;
use crate::date_range::DateRange;
use crate::discovery;
use crate::environments;
use crate::evolution;
use crate::inference::{CancellationToken, FireworksClient};
use crate::insights;
use crate::opportunities;
use crate::optimizer;
use crate::pricing;
use crate::project_intel;
use crate::project_memory;
use crate::provenance;
use crate::quality;
use crate::remediation;
use crate::semantic;
use crate::semantic_dev;
use crate::workload;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ScanRuntimeStatus {
    pub scanning: bool,
    /// The last scan to start found no earlier finished scan.
    pub first_scan: bool,
    pub last_started_at: Option<String>,
    pub last_completed_at: Option<String>,
    pub last_error: Option<String>,
}

impl ScanRuntimeStatus {
    pub fn start(&mut self, first_scan: bool) {
        self.scanning = true;
        self.first_scan = first_scan;
        self.last_started_at = Some(chrono::Utc::now().to_rfc3339());
        self.last_error = None;
    }
}

/// True until a scan has read all of one agent. A first scan that was stopped
/// in the middle still counts as the first.
pub fn is_first_scan(db: &Database) -> bool {
    let conn = db.conn.lock().unwrap();
    conn.query_row(
        "SELECT NOT EXISTS (SELECT 1 FROM sources WHERE last_scanned_at IS NOT NULL)",
        [],
        |row| row.get(0),
    )
    .unwrap_or(false)
}

#[derive(Clone)]
pub struct AppState {
    pub db: Database,
    /// Replaced when the user saves a key in Settings.
    pub fireworks_client: Arc<RwLock<FireworksClient>>,
    pub config: AppConfig,
    pub scan_status: Arc<Mutex<ScanRuntimeStatus>>,
}

impl AppState {
    /// The Fireworks client with the current key and model.
    pub fn fireworks(&self) -> FireworksClient {
        self.fireworks_client.read().unwrap().clone()
    }
}

/// Run a heavy read-only analytics query on a dedicated read-only WAL
/// connection inside a blocking thread. This keeps slow analytics scans from
/// holding `state.db.conn` and blocking `/api/status`, `/api/overview` or
/// `/api/sessions`. Falls back to the shared connection for non-file databases
/// such as `:memory:` test databases.
pub(crate) async fn run_read_only<T, F>(db: Database, query: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&rusqlite::Connection) -> anyhow::Result<T> + Send + 'static,
{
    let joined = tokio::task::spawn_blocking(move || {
        // A read-only WAL connection requires a real database file. Opening
        // `:memory:` read-only would create a second, empty in-memory
        // database, so non-file databases (tests) use the shared connection.
        if db.path.as_os_str() != ":memory:" && db.path.is_file() {
            if let Ok(conn) = db.read_conn() {
                return query(&conn);
            }
        }
        let conn = db.conn.lock().unwrap();
        query(&conn)
    })
    .await
    .map_err(|e| format!("read task failed: {e}"))?;
    joined.map_err(|e| e.to_string())
}

/// Run a query that may persist cache rows on a dedicated read-write WAL
/// connection inside a blocking thread. Falls back to the shared connection
/// for non-file databases such as `:memory:` test databases.
pub(crate) async fn run_concurrent_rw<T, F>(db: Database, query: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&rusqlite::Connection) -> anyhow::Result<T> + Send + 'static,
{
    let joined = tokio::task::spawn_blocking(move || {
        if db.path.as_os_str() != ":memory:" && db.path.is_file() {
            if let Ok(conn) = db.filtered_rw_conn() {
                return query(&conn);
            }
        }
        let conn = db.conn.lock().unwrap();
        query(&conn)
    })
    .await
    .map_err(|e| format!("rw task failed: {e}"))?;
    joined.map_err(|e| e.to_string())
}

/// Like `run_concurrent_rw`, limited to the past 24 hours when `range_kind`
/// asks for it. In-memory test databases always use the whole history.
pub(crate) async fn run_ranged<T, F>(db: Database, range_kind: &str, query: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&rusqlite::Connection) -> anyhow::Result<T> + Send + 'static,
{
    let windowed = range_kind == "24h" && db.path.is_file();
    run_concurrent_rw(db, move |conn| {
        if windowed {
            crate::window::apply(conn, &crate::window::since())?;
        }
        query(conn)
    })
    .await
}

/// Serve an expensive report from the prepared facts until the data changes.
fn cached_report<T: Serialize>(
    conn: &rusqlite::Connection,
    key: &str,
    build: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<serde_json::Value> {
    let fingerprint = format!(
        "{}|{}",
        env!("CARGO_PKG_VERSION"),
        insights::data_fingerprint(conn)?
    );
    crate::prepared::get_or_build(conn, &format!("report:{key}"), &fingerprint, || {
        Ok(serde_json::to_value(build()?)?)
    })
}

pub(crate) fn diagnostics_report(
    conn: &rusqlite::Connection,
    project_id: Option<i64>,
) -> anyhow::Result<serde_json::Value> {
    cached_report(conn, &format!("diagnostics:{project_id:?}"), || {
        project_intel::compute_config_diagnostics(conn, project_id)
    })
}

fn workload_report(
    conn: &rusqlite::Connection,
    kind: &str,
    from: Option<&str>,
    to: Option<&str>,
) -> anyhow::Result<serde_json::Value> {
    cached_report(conn, &format!("workload:{kind}:{from:?}:{to:?}"), || {
        workload::compute_workload_fingerprint(conn, from, to)
    })
}

/// Refresh recommendations when the data changed, and return the summary.
fn remediation_summary(
    conn: &rusqlite::Connection,
    project_id: Option<i64>,
) -> anyhow::Result<serde_json::Value> {
    cached_report(conn, &format!("remediation:{project_id:?}"), || {
        let refreshed = remediation::refresh_recommendations(conn, project_id)?;
        Ok(serde_json::json!({
            "generated_at": refreshed.generated_at,
            "summary": refreshed.summary,
        }))
    })
}

/// Prepare the slow reports in the background once a scan has finished, so
/// the first visit to a page does not wait for them.
pub fn warm_caches(db: Database) {
    tokio::task::spawn_blocking(move || {
        let Ok(conn) = db.filtered_rw_conn() else {
            return;
        };
        let _ = crate::trends::refresh(&conn, true);
        let _ = remediation_summary(&conn, None);
        let _ = diagnostics_report(&conn, None);
        for kind in ["7d", "30d", "all"] {
            let range = DateRange::resolve(Some(kind), None, None);
            let _ = workload_report(&conn, kind, range.from.as_deref(), range.to.as_deref());
        }
    });
}

#[derive(Debug, Deserialize)]
pub struct SessionsQuery {
    pub source: Option<String>,
    pub project_id: Option<i64>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
    pub quality: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub q: Option<String>,
    pub sort: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct OverviewQuery {
    pub range: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub compare: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct EvolutionQuery {
    pub range: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub metric: Option<String>,
    pub breakdown: Option<String>,
    pub granularity: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct InsightsQuery {
    pub range: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub category: Option<String>,
    pub project_id: Option<i64>,
    pub source: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct InsightSessionsQuery {
    pub kind: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct OpportunitiesQuery {
    pub range: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub project_id: Option<i64>,
    pub source: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct SemanticDevQuery {
    pub range: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub project_id: Option<i64>,
    pub source: Option<String>,
    pub mode: Option<String>,
    pub spending_limit_usd: Option<f64>,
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

#[derive(Debug, Deserialize, Default)]
pub struct WorkSearchQuery {
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub project: Option<i64>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct WorkloadQuery {
    pub range: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
pub struct RefineWorkloadRequest {
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ActivityQuery {
    pub range: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub project_id: Option<i64>,
    pub cap_secs: Option<i64>,
}

pub fn build_router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/api/status", get(api_status))
        .route("/api/overview", get(api_overview))
        .route("/api/usage/hourly", get(api_usage_hourly))
        .route("/api/projects", get(api_projects))
        .route("/api/sessions", get(api_sessions))
        .route("/api/sessions/{id}", get(api_session_detail))
        .route("/api/events/{id}/session", get(api_event_session))
        .route("/api/search", get(api_search))
        .route("/api/work/search", get(api_work_search))
        .route("/api/work/filters", get(api_work_filters))
        .route("/api/data-quality", get(api_data_quality))
        .route("/api/evolution", get(api_evolution))
        .route("/api/insights", get(api_insights))
        .route("/api/insights/{id}", get(api_insight_detail))
        .route("/api/insights/{id}/sessions", get(api_insight_sessions))
        .route("/api/opportunities", get(api_opportunities))
        .route("/api/semantic-dev/status", get(api_semantic_status))
        .route("/api/semantic-dev/preview", get(api_semantic_preview))
        .route("/api/semantic-dev/fixture", get(api_semantic_fixture))
        .route("/api/projects/recompute", post(api_projects_recompute))
        .route("/api/provenance/recompute", post(api_provenance_recompute))
        .route("/api/pricing/recompute", post(api_pricing_recompute))
        .route(
            "/api/projects/identity/recompute",
            post(api_project_identity_recompute),
        )
        .route("/api/telemetry/integrity", get(api_telemetry_integrity))
        .route("/api/telemetry/recompute", post(api_telemetry_recompute))
        .route("/api/scan", post(api_scan))
        .route("/api/workload/fingerprint", get(api_workload_fingerprint))
        .route("/api/workload/refine", post(api_workload_refine))
        .route("/api/analytics/activity", get(api_analytics_activity))
        .route("/api/trends/facts", get(api_trend_facts))
        .route("/api/recall", get(api_recall))
        .route("/api/remediation", get(api_remediation))
        .route("/api/remediation/{id}/state", post(api_remediation_state))
        .route(
            "/api/remediation/{id}/followup",
            get(api_remediation_followup),
        )
        .route(
            "/api/projects/{id}/context-handoff",
            post(api_context_handoff),
        )
        .route("/api/projects/{id}/memory", get(api_project_memory))
        .route(
            "/api/projects/{id}/memory/proposed-instructions",
            get(api_project_memory_proposed_instructions),
        )
        .route(
            "/api/projects/{id}/memory/draft-instructions",
            post(api_project_memory_draft_instructions),
        )
        .route(
            "/api/projects/{id}/memory/{memory_id}/confirm",
            post(api_project_memory_confirm),
        )
        .merge(crate::sources::routes())
        .merge(crate::removed_projects::routes())
        .merge(optimizer::api::routes())
        .merge(benchmarks::api::routes())
        .merge(environments::api::routes())
        .merge(semantic::api::routes())
        .merge(project_intel::routes())
        .merge(crate::raven::routes())
        .merge(crate::fireworks_settings::routes())
        .fallback(serve_static)
        .with_state(state)
}

async fn api_status(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let background_scan = state.scan_status.lock().unwrap().clone();
    let wsl = state.config.wsl.enabled;
    let db_path = state.db.path.to_string_lossy().to_string();
    let fireworks_configured = state.fireworks().is_configured();
    let openrouter_configured = AppConfig::load()
        .unwrap_or_default()
        .openrouter
        .effective_api_key()
        .0
        .is_some();
    match run_read_only(state.db.clone(), move |conn| {
        let status = analytics::get_status(conn, &db_path, fireworks_configured)?;
        let distros = if wsl {
            crate::wsl::distros()
        } else {
            Vec::new()
        };
        Ok((status, distros))
    })
    .await
    {
        Ok((v, distros)) => {
            let commands = crate::cli::init::agent_commands_for(&v.sources);
            let mut json = serde_json::to_value(v).unwrap_or_else(|_| serde_json::json!({}));
            if let Some(obj) = json.as_object_mut() {
                obj.insert("wsl".to_string(), serde_json::json!(distros));
                obj.insert(
                    "background_scan".to_string(),
                    serde_json::to_value(background_scan).unwrap_or(serde_json::Value::Null),
                );
                obj.insert(
                    "openrouter_configured".to_string(),
                    serde_json::Value::Bool(openrouter_configured),
                );
                obj.insert("agent_commands".to_string(), serde_json::json!(commands));
            }
            (StatusCode::OK, Json(json)).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

async fn api_overview(
    State(state): State<Arc<AppState>>,
    Query(q): Query<OverviewQuery>,
) -> impl IntoResponse {
    let range = DateRange::resolve(q.range.as_deref(), q.from.as_deref(), q.to.as_deref());
    let compare = q.compare.as_deref().unwrap_or("none").to_string();
    let kind = range.kind.clone();
    match run_ranged(state.db.clone(), &kind, move |conn| {
        analytics::get_overview_with_options(conn, &range, &compare)
    })
    .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

async fn api_usage_hourly(
    State(state): State<Arc<AppState>>,
    Query(q): Query<OverviewQuery>,
) -> impl IntoResponse {
    let range = DateRange::resolve(q.range.as_deref(), q.from.as_deref(), q.to.as_deref());
    let kind = range.kind.clone();
    match run_ranged(state.db.clone(), &kind, move |conn| {
        analytics::get_hourly_usage(conn, &range)
    })
    .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

/// Facts for the Trends page. The page computes every period from them.
async fn api_trend_facts(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    match run_concurrent_rw(state.db.clone(), |conn| {
        crate::trends::refresh(conn, false)?;
        crate::trends::facts(conn)
    })
    .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

async fn api_projects(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    match run_read_only(state.db.clone(), move |conn| {
        analytics::list_projects(conn, 100)
    })
    .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

async fn api_sessions(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SessionsQuery>,
) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let offset = q.offset.unwrap_or(0).max(0);
    let source = q.source;
    let project_id = q.project_id;
    let quality = q.quality;
    let from = q.from;
    let to = q.to;
    match run_read_only(state.db.clone(), move |conn| {
        analytics::list_sessions_page_scoped(
            conn,
            source.as_deref(),
            project_id,
            quality.as_deref(),
            from.as_deref(),
            to.as_deref(),
            q.q.as_deref(),
            q.sort.as_deref(),
            limit,
            offset,
        )
    })
    .await
    {
        Ok((v, has_more)) => {
            let mut headers = HeaderMap::new();
            headers.insert(
                "x-palinex-has-more",
                HeaderValue::from_static(if has_more { "true" } else { "false" }),
            );
            (StatusCode::OK, headers, Json(v)).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

async fn api_event_session(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match run_read_only(state.db.clone(), move |conn| {
        analytics::session_of_event(conn, id)
    })
    .await
    {
        Ok(Some((session_id, seq))) => {
            Json(serde_json::json!({ "session_id": session_id, "seq": seq })).into_response()
        }
        Ok(None) => json_error(
            StatusCode::NOT_FOUND,
            "This event is no longer in the index.".to_string(),
        ),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

async fn api_session_detail(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Query(q): Query<SessionDetailQuery>,
) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(500).clamp(1, 1000);
    let offset = q.offset.unwrap_or(0).max(0);
    match run_read_only(state.db.clone(), move |conn| {
        analytics::get_session_detail_paginated(conn, &id, limit, offset)
    })
    .await
    {
        Ok(Some(v)) => (StatusCode::OK, Json(v)).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "Session not found").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

async fn api_search(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SearchQuery>,
) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(40).clamp(1, 100);
    let query = q.q;
    match run_read_only(state.db.clone(), move |conn| {
        analytics::search_events(conn, &query, limit)
    })
    .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

async fn api_work_search(
    State(state): State<Arc<AppState>>,
    Query(q): Query<WorkSearchQuery>,
) -> impl IntoResponse {
    let query = q.q.unwrap_or_default().trim().to_string();
    let limit = q.limit.unwrap_or(60).clamp(1, 200);
    match run_concurrent_rw(
        state.db.clone(),
        move |conn| -> anyhow::Result<serde_json::Value> {
            let sessions = analytics::search_work_sessions(
                conn,
                &query,
                q.agent.as_deref(),
                q.model.as_deref(),
                q.project,
                q.from.as_deref(),
                q.to.as_deref(),
                limit,
            )?;
            let projects = if query.is_empty() {
                Vec::new()
            } else {
                analytics::search_work_projects(conn, &query)?
            };
            let fixes = if query.is_empty() {
                Vec::new()
            } else {
                run_recall(conn, q.project, &query, 5)
                    .map(|r| r.items)
                    .unwrap_or_default()
            };
            Ok(serde_json::json!({
                "sessions": sessions,
                "projects": projects,
                "fixes": fixes,
            }))
        },
    )
    .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

async fn api_work_filters(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    match run_read_only(state.db.clone(), analytics::work_filters).await {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

async fn api_data_quality(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    match run_read_only(state.db.clone(), move |conn| {
        quality::get_data_quality(conn)
    })
    .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

async fn api_evolution(
    State(state): State<Arc<AppState>>,
    Query(q): Query<EvolutionQuery>,
) -> impl IntoResponse {
    let range = DateRange::resolve(q.range.as_deref(), q.from.as_deref(), q.to.as_deref());
    let kind = range.kind.clone();
    match run_ranged(state.db.clone(), &kind, move |conn| {
        evolution::get_evolution(
            conn,
            &range,
            q.metric.as_deref(),
            q.breakdown.as_deref(),
            q.granularity.as_deref(),
        )
    })
    .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

async fn api_insights(
    State(state): State<Arc<AppState>>,
    Query(q): Query<InsightsQuery>,
) -> impl IntoResponse {
    let range = DateRange::resolve(q.range.as_deref(), q.from.as_deref(), q.to.as_deref());
    let filter = insights::InsightFilter {
        category: q.category.clone(),
        project_id: q.project_id,
        source: q.source.clone(),
    };
    let kind = range.kind.clone();
    match run_ranged(state.db.clone(), &kind, move |conn| {
        insights::get_insights(conn, &range, &filter)
    })
    .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

async fn api_insight_detail(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    match insights::get_insight_detail(&conn, id) {
        Ok(Some(v)) => (StatusCode::OK, Json(v)).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "Insight not found").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_insight_sessions(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Query(q): Query<InsightSessionsQuery>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let offset = q.offset.unwrap_or(0).max(0);
    let kind = q.kind.as_deref().unwrap_or("supporting");
    match insights::get_insight_sessions(
        &conn,
        id,
        kind,
        q.from.as_deref(),
        q.to.as_deref(),
        limit,
        offset,
    ) {
        Ok(Some(v)) => (StatusCode::OK, Json(v)).into_response(),
        Ok(None) => (StatusCode::NOT_FOUND, "Insight not found").into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_opportunities(
    State(state): State<Arc<AppState>>,
    Query(q): Query<OpportunitiesQuery>,
) -> impl IntoResponse {
    let range = DateRange::resolve(q.range.as_deref(), q.from.as_deref(), q.to.as_deref());
    let filter = opportunities::OpportunityFilter {
        project_id: q.project_id,
        source: q.source.clone(),
    };
    let kind = range.kind.clone();
    match run_ranged(state.db.clone(), &kind, move |conn| {
        opportunities::get_opportunities(conn, &range, &filter)
    })
    .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e).into_response(),
    }
}

async fn api_semantic_status(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SemanticDevQuery>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    let range = DateRange::resolve(q.range.as_deref(), q.from.as_deref(), q.to.as_deref());
    let scope = semantic_dev::SemanticScope {
        project_id: q.project_id,
        source: q.source.clone(),
    };
    match semantic_dev::get_semantic_status(
        &conn,
        state.fireworks().is_configured(),
        &state.fireworks().base_url,
        &range,
        &scope,
    ) {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_semantic_preview(
    State(state): State<Arc<AppState>>,
    Query(q): Query<SemanticDevQuery>,
) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    let range = DateRange::resolve(q.range.as_deref(), q.from.as_deref(), q.to.as_deref());
    let scope = semantic_dev::SemanticScope {
        project_id: q.project_id,
        source: q.source.clone(),
    };
    match semantic_dev::get_semantic_preview(&conn, &range, &scope) {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_semantic_fixture(Query(q): Query<SemanticDevQuery>) -> impl IntoResponse {
    let mode = q.mode.as_deref().unwrap_or("task_level_redacted");
    let limit = q.spending_limit_usd.unwrap_or(25.0).max(0.0);
    (
        StatusCode::OK,
        Json(semantic_dev::get_semantic_fixture(mode, limit)),
    )
        .into_response()
}

/// Connection for repairs that write to tables a source filter would hide.
fn unfiltered_conn(db: &Database) -> anyhow::Result<rusqlite::Connection> {
    db.concurrent_rw_conn()
}

async fn api_projects_recompute(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let mut conn = match unfiltered_conn(&state.db) {
        Ok(conn) => conn,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    match recompute_project_attributions(&mut conn) {
        Ok(v) => {
            let _ = insights::invalidate_cache(&conn);
            (StatusCode::OK, Json(v)).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

#[derive(Debug, Serialize)]
struct TelemetryIntegrityResponse {
    provenance: provenance::ProvenanceSummary,
    pricing: pricing::PricingReconciliation,
    project_identity: discovery::ProjectIdentitySummary,
    data_quality: quality::DataQualityResponse,
}

async fn api_telemetry_integrity(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let conn = state.db.conn.lock().unwrap();
    let result = (|| -> anyhow::Result<TelemetryIntegrityResponse> {
        Ok(TelemetryIntegrityResponse {
            provenance: provenance::get_provenance_summary(&conn)?,
            pricing: pricing::get_pricing_reconciliation(&conn)?,
            project_identity: discovery::get_project_identity_summary(&conn)?,
            data_quality: quality::get_data_quality(&conn)?,
        })
    })();
    match result {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_provenance_recompute(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let mut conn = match unfiltered_conn(&state.db) {
        Ok(conn) => conn,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    match provenance::recompute_provenance(&mut conn) {
        Ok(v) => {
            let _ = insights::invalidate_cache(&conn);
            (StatusCode::OK, Json(v)).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_pricing_recompute(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let mut conn = match unfiltered_conn(&state.db) {
        Ok(conn) => conn,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    match pricing::recompute_pricing(&mut conn) {
        Ok(v) => {
            let _ = insights::invalidate_cache(&conn);
            (StatusCode::OK, Json(v)).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_project_identity_recompute(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let mut conn = match unfiltered_conn(&state.db) {
        Ok(conn) => conn,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    match discovery::recompute_project_identities(&mut conn) {
        Ok(v) => {
            let _ = insights::invalidate_cache(&conn);
            (StatusCode::OK, Json(v)).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_telemetry_recompute(State(state): State<Arc<AppState>>) -> impl IntoResponse {
    let mut conn = match unfiltered_conn(&state.db) {
        Ok(conn) => conn,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    };
    let result = (|| -> anyhow::Result<serde_json::Value> {
        let identities = discovery::recompute_project_identities(&mut conn)?;
        let provenance = provenance::recompute_provenance(&mut conn)?;
        let pricing = pricing::recompute_pricing(&mut conn)?;
        Ok(serde_json::json!({
            "project_identity": identities,
            "provenance": provenance,
            "pricing": pricing,
        }))
    })();
    match result {
        Ok(v) => {
            let _ = insights::invalidate_cache(&conn);
            (StatusCode::OK, Json(v)).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
    }
}

async fn api_workload_fingerprint(
    State(state): State<Arc<AppState>>,
    Query(q): Query<WorkloadQuery>,
) -> impl IntoResponse {
    let kind = q.range.unwrap_or_default();
    let report_kind = kind.clone();
    match run_ranged(state.db.clone(), &kind, move |conn| {
        workload_report(conn, &report_kind, q.from.as_deref(), q.to.as_deref())
    })
    .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

async fn api_workload_refine(State(state): State<Arc<AppState>>, body: Bytes) -> impl IntoResponse {
    let req: RefineWorkloadRequest = if body.is_empty() {
        RefineWorkloadRequest::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(req) => req,
            Err(err) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({
                        "error": format!("invalid refine request JSON: {err}")
                    })),
                )
                    .into_response()
            }
        }
    };
    if !state.fireworks().semantic_ready() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({
                "error": "Fireworks is not configured. Add an API key in Settings"
            })),
        )
            .into_response();
    }
    let model = match state.fireworks().config.model_or_err() {
        Ok(model) => model.to_string(),
        Err(err) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": err.to_string() })),
            )
                .into_response()
        }
    };
    let cancel = CancellationToken::new();
    let fireworks = state.fireworks();
    match workload::refine_workload_fingerprint(
        state.db.conn.clone(),
        &fireworks,
        &model,
        req.from.as_deref(),
        req.to.as_deref(),
        &cancel,
    )
    .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

async fn api_analytics_activity(
    State(state): State<Arc<AppState>>,
    Query(q): Query<ActivityQuery>,
) -> impl IntoResponse {
    let kind = q.range.clone().unwrap_or_default();
    match run_ranged(state.db.clone(), &kind, move |conn| {
        activity::compute_activity_metrics(
            conn,
            q.from.as_deref(),
            q.to.as_deref(),
            q.project_id,
            q.cap_secs,
        )
    })
    .await
    {
        Ok(v) => (StatusCode::OK, Json(v)).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": e })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub struct ScanQuery {
    /// A stopped WSL distro to start and read.
    pub wsl: Option<String>,
}

async fn api_scan(
    State(state): State<Arc<AppState>>,
    Query(query): Query<ScanQuery>,
) -> impl IntoResponse {
    let mut config = state.config.clone();
    if let Some(name) = query.wsl {
        if !config.wsl.enabled || !crate::wsl::distros().iter().any(|d| d.name == name) {
            return (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": format!("There is no WSL distro '{name}'.") })),
            )
                .into_response();
        }
        config.wsl.start = vec![name];
    }
    let first_scan = is_first_scan(&state.db);
    {
        let mut status = state.scan_status.lock().unwrap();
        if status.scanning {
            return (
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "A scan is already in progress."
                })),
            )
                .into_response();
        }
        status.start(first_scan);
    }

    let db = state.db.clone();
    let result =
        tokio::task::spawn_blocking(move || -> anyhow::Result<crate::adapters::ScanSummary> {
            // Use a dedicated read-write WAL connection for real database files so
            // HTTP reads stay responsive while the scan runs. Only non-file
            // databases such as `:memory:` tests fall back to the shared lock.
            if db.path.as_os_str() != ":memory:" && db.path.is_file() {
                let mut conn = db.concurrent_rw_conn()?;
                let result = run_full_scan(&mut conn, &config);
                if result.is_ok() {
                    let _ = insights::invalidate_cache(&conn);
                }
                result
            } else {
                let mut conn = db.conn.lock().unwrap();
                let result = run_full_scan(&mut conn, &config);
                if result.is_ok() {
                    let _ = insights::invalidate_cache(&conn);
                }
                result
            }
        })
        .await;

    match result {
        Ok(Ok(summary)) => {
            {
                let mut status = state.scan_status.lock().unwrap();
                status.scanning = false;
                status.last_completed_at = Some(chrono::Utc::now().to_rfc3339());
                status.last_error = None;
            }
            warm_caches(state.db.clone());
            (StatusCode::OK, Json(summary)).into_response()
        }
        Ok(Err(e)) => {
            let message = e.to_string();
            {
                let mut status = state.scan_status.lock().unwrap();
                status.scanning = false;
                status.last_error = Some(message.clone());
            }
            (StatusCode::INTERNAL_SERVER_ERROR, message).into_response()
        }
        Err(join_err) => {
            let message = format!("scan task failed: {join_err}");
            {
                let mut status = state.scan_status.lock().unwrap();
                status.scanning = false;
                status.last_error = Some(message.clone());
            }
            (StatusCode::INTERNAL_SERVER_ERROR, message).into_response()
        }
    }
}

fn json_error(status: StatusCode, message: impl Into<String>) -> axum::response::Response {
    (status, Json(serde_json::json!({ "error": message.into() }))).into_response()
}

fn error_status_for(message: &str) -> StatusCode {
    let lower = message.to_ascii_lowercase();
    if lower.contains("not found") {
        StatusCode::NOT_FOUND
    } else if lower.contains("invalid")
        || lower.contains("must not")
        || lower.contains("no confirmed")
        || lower.contains("unsupported")
    {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct ContextHandoffRequest {
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub source_session_id: Option<String>,
    #[serde(default)]
    pub relevant_paths: Vec<String>,
    #[serde(default)]
    pub budget: Option<String>,
    #[serde(default)]
    pub include_stale: bool,
}

async fn api_context_handoff(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    body: Bytes,
) -> impl IntoResponse {
    let req: ContextHandoffRequest = if body.iter().all(|b| b.is_ascii_whitespace()) {
        ContextHandoffRequest::default()
    } else {
        match serde_json::from_slice::<ContextHandoffRequest>(&body) {
            Ok(req) => req,
            Err(e) => {
                return json_error(
                    StatusCode::BAD_REQUEST,
                    format!("invalid request body: {e}"),
                );
            }
        }
    };
    let budget_raw = req.budget.clone().unwrap_or_else(|| "standard".to_string());
    let task = req
        .task
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    let source_session_id = req
        .source_session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let relevant_paths = req.relevant_paths.clone();
    let include_stale = req.include_stale;
    match run_concurrent_rw(state.db.clone(), move |conn| {
        let root = project_intel::project_root_path(conn, id)?;
        // Watermark-based incremental project memory refresh (fast when unchanged).
        let _ = project_memory::refresh_project_memory(conn, id, root.as_deref());
        let query = context_retrieval_query(
            id,
            task,
            source_session_id,
            relevant_paths,
            &budget_raw,
            include_stale,
            root,
        );
        context_retrieval::assemble_task_handoff(conn, &query)
    })
    .await
    {
        Ok(handoff) => (StatusCode::OK, Json(handoff)).into_response(),
        Err(e) => json_error(error_status_for(&e), e),
    }
}

#[allow(clippy::too_many_arguments)]
fn context_retrieval_query(
    project_id: i64,
    task: Option<String>,
    source_session_id: Option<String>,
    relevant_paths: Vec<String>,
    budget_raw: &str,
    include_stale: bool,
    project_root: Option<std::path::PathBuf>,
) -> context_retrieval::ContextQuery {
    context_retrieval::ContextQuery {
        project_id,
        task,
        source_session_id,
        relevant_paths,
        branch: None,
        budget: context_retrieval::ContextBudget::from_str_lossy(budget_raw),
        include_stale,
        project_root,
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct ProjectMemoryQuery {
    #[serde(default)]
    pub include_stale: Option<bool>,
}

async fn api_project_memory(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
    Query(q): Query<ProjectMemoryQuery>,
) -> impl IntoResponse {
    let include_stale = q.include_stale.unwrap_or(false);
    match run_concurrent_rw(state.db.clone(), move |conn| {
        let root = project_intel::project_root_path(conn, id)?;
        let summary = project_memory::refresh_project_memory(conn, id, root.as_deref())?;
        let records = project_memory::list_project_memory(conn, id, include_stale)?;
        Ok(serde_json::json!({
            "project_id": id,
            "canonical_project_id": summary.canonical_project_id,
            "summary": summary,
            "records": records,
        }))
    })
    .await
    {
        Ok(payload) => (StatusCode::OK, Json(payload)).into_response(),
        Err(e) => json_error(error_status_for(&e), e),
    }
}

#[derive(Debug, Deserialize)]
pub struct MemoryConfirmRequest {
    pub state: String,
}

async fn api_project_memory_confirm(
    State(state): State<Arc<AppState>>,
    Path((id, memory_id)): Path<(i64, i64)>,
    body: Bytes,
) -> impl IntoResponse {
    let req: MemoryConfirmRequest = match serde_json::from_slice(&body) {
        Ok(req) => req,
        Err(e) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                format!("invalid request body: {e}"),
            );
        }
    };
    let Some(new_state) = project_memory::UserConfirmationState::parse(&req.state) else {
        return json_error(
            StatusCode::BAD_REQUEST,
            format!(
                "invalid state '{}'; expected confirmed, rejected, or none",
                req.state
            ),
        );
    };
    match run_concurrent_rw(state.db.clone(), move |conn| {
        let canonical = project_memory::canonical_project_id(conn, id)?;
        let owner: Option<i64> = conn
            .query_row(
                "SELECT canonical_project_id FROM project_memory WHERE id = ?1",
                rusqlite::params![memory_id],
                |r| r.get(0),
            )
            .optional()?;
        match owner {
            Some(owner_id) if owner_id == canonical => {}
            _ => anyhow::bail!("memory record {memory_id} not found for project {id}"),
        }
        project_memory::set_memory_confirmation(conn, memory_id, new_state)?
            .ok_or_else(|| anyhow::anyhow!("memory record {memory_id} not found"))
    })
    .await
    {
        Ok(record) => (StatusCode::OK, Json(record)).into_response(),
        Err(e) => json_error(error_status_for(&e), e),
    }
}

async fn api_project_memory_proposed_instructions(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match run_concurrent_rw(state.db.clone(), move |conn| {
        let root = project_intel::project_root_path(conn, id)?;
        project_memory::propose_project_instructions(conn, id, root.as_deref())
    })
    .await
    {
        Ok(block) => (StatusCode::OK, Json(block)).into_response(),
        Err(e) => json_error(error_status_for(&e), e),
    }
}

/// Create a reviewable draft `AGENTS.md` artifact from confirmed project memory
/// using the existing optimizer preview/apply/revert flow. Machine-local
/// prerequisites are never included in the shared markdown.
async fn api_project_memory_draft_instructions(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> impl IntoResponse {
    match run_concurrent_rw(state.db.clone(), move |conn| {
        let project = optimizer::resolve_project(conn, id)?;
        let root = std::path::PathBuf::from(&project.root_path);
        let block = project_memory::propose_project_instructions(conn, id, Some(root.as_path()))?;
        let markdown = block.persistent_project_markdown.trim();
        if markdown.is_empty() {
            anyhow::bail!(
                "no confirmed project memory available to draft AGENTS.md for project {id}"
            );
        }
        let prepared = optimizer::apply::prepare_target_for_generation(
            &project.root_path,
            "AGENTS.md",
            markdown,
        )
        .map_err(|e| anyhow::anyhow!("{e}"))?;
        let doc = optimizer::ArtifactEvidenceDocument {
            evidence: optimizer::EvidenceBundle::default(),
            redaction: optimizer::empty_redaction_report(),
            generation: optimizer::GenerationInfo {
                mode: "project_memory_offline".to_string(),
                model: "offline".to_string(),
                cache_hit: false,
                token_budget: "standard".to_string(),
                max_tokens: 1000,
                prompt_version: "project_memory_instructions_v1".to_string(),
                schema_version: "1".to_string(),
                cache_key: String::new(),
                fallback_reason: None,
            },
        };
        let evidence_json = serde_json::to_string(&doc)?;
        let now = optimizer::now_rfc3339();
        let token_estimate =
            optimizer::estimate_tokens(prepared.proposed_content.chars().count()) as i64;
        conn.execute(
            "INSERT INTO generated_artifacts (
                project_id, artifact_type, target_path, title, content, previous_content,
                diff_text, token_estimate, evidence_json, status, created_at, applied_at
             ) VALUES (?1, 'agents_md', 'AGENTS.md', ?2, ?3, ?4, ?5, ?6, ?7, 'draft', ?8, NULL)",
            rusqlite::params![
                project.id,
                "AGENTS.md (from project memory)",
                prepared.proposed_content,
                prepared.previous_content,
                prepared.diff_text,
                token_estimate,
                evidence_json,
                now
            ],
        )?;
        let artifact_id = conn.last_insert_rowid();
        let record = optimizer::generator::load_artifact(conn, artifact_id)?
            .ok_or_else(|| anyhow::anyhow!("draft artifact {artifact_id} not found"))?;
        let links = optimizer::generator::get_artifact_links(conn, artifact_id)?;
        let evidence_document = record.evidence_document;
        Ok(optimizer::api::ArtifactDetailResponse {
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
            evidence: evidence_document.evidence,
            redaction: evidence_document.redaction,
            generation: evidence_document.generation,
            links,
        })
    })
    .await
    {
        Ok(detail) => (StatusCode::CREATED, Json(detail)).into_response(),
        Err(e) => json_error(error_status_for(&e), e),
    }
}

#[derive(Debug, Deserialize)]
pub struct RecallQuery {
    pub q: String,
    pub project_id: Option<i64>,
    pub all: Option<bool>,
    pub limit: Option<i64>,
}

async fn api_recall(
    State(state): State<Arc<AppState>>,
    Query(q): Query<RecallQuery>,
) -> impl IntoResponse {
    let limit = q.limit.unwrap_or(5).clamp(1, 50) as usize;
    let project_id = if q.all.unwrap_or(false) {
        None
    } else {
        q.project_id
    };
    let query = q.q;
    match run_concurrent_rw(state.db.clone(), move |conn| {
        run_recall(conn, project_id, &query, limit)
    })
    .await
    {
        Ok(response) => (StatusCode::OK, Json(response)).into_response(),
        Err(e) => json_error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct RemediationQuery {
    #[serde(default)]
    pub project_id: Option<i64>,
    #[serde(default)]
    pub include_dismissed: Option<bool>,
    #[serde(default)]
    pub limit: Option<i64>,
}

async fn api_remediation(
    State(state): State<Arc<AppState>>,
    Query(q): Query<RemediationQuery>,
) -> impl IntoResponse {
    let project_id = q.project_id;
    let include_dismissed = q.include_dismissed.unwrap_or(false);
    let limit = q.limit.unwrap_or(5).clamp(1, 100) as usize;
    match run_concurrent_rw(state.db.clone(), move |conn| {
        let refreshed = remediation_summary(conn, project_id)?;
        let recommendations =
            remediation::list_recommendations(conn, project_id, include_dismissed, limit)?;
        Ok(serde_json::json!({
            "generated_at": refreshed["generated_at"],
            "project_id": project_id,
            "summary": refreshed["summary"],
            "recommendations": recommendations,
        }))
    })
    .await
    {
        Ok(payload) => (StatusCode::OK, Json(payload)).into_response(),
        Err(e) => json_error(error_status_for(&e), e),
    }
}

#[derive(Debug, Deserialize)]
pub struct RemediationStateRequest {
    pub state: String,
}

async fn api_remediation_state(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    body: Bytes,
) -> impl IntoResponse {
    let req: RemediationStateRequest = match serde_json::from_slice(&body) {
        Ok(req) => req,
        Err(e) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                format!("invalid request body: {e}"),
            );
        }
    };
    let Some(new_state) = remediation::RecommendationState::parse(&req.state) else {
        return json_error(
            StatusCode::BAD_REQUEST,
            format!(
                "invalid state '{}'; expected dismissed, accepted, actionable, or resolved",
                req.state
            ),
        );
    };
    match run_concurrent_rw(state.db.clone(), move |conn| {
        match remediation::set_recommendation_state(conn, &id, new_state)? {
            Some(rec) => Ok(rec),
            None => anyhow::bail!("recommendation {id} not found"),
        }
    })
    .await
    {
        Ok(rec) => (StatusCode::OK, Json(rec)).into_response(),
        Err(e) => json_error(error_status_for(&e), e),
    }
}

async fn api_remediation_followup(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    match run_concurrent_rw(
        state.db.clone(),
        move |conn| match remediation::evaluate_followup(conn, &id)? {
            Some(assessment) => Ok(assessment),
            None => anyhow::bail!("recommendation {id} not found"),
        },
    )
    .await
    {
        Ok(assessment) => (StatusCode::OK, Json(assessment)).into_response(),
        Err(e) => json_error(error_status_for(&e), e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn run_read_only_uses_read_only_wal_connection_for_file_dbs() {
        let path =
            std::env::temp_dir().join(format!("palinex_readonly_test_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));

        let db = Database::open(&path).unwrap();
        {
            let conn = db.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO projects (name, root_path, created_at, updated_at)
                 VALUES ('readonly-probe','/tmp/ro','2026-01-01','2026-01-01')",
                [],
            )
            .unwrap();
        }

        // Reads see committed data through the dedicated read-only connection.
        let count: i64 = run_read_only(db.clone(), |conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM projects WHERE name = 'readonly-probe'",
                [],
                |r| r.get(0),
            )?)
        })
        .await
        .unwrap();
        assert_eq!(count, 1);

        // Writes must be rejected: the connection is genuinely read-only.
        let write_result: Result<(), String> = run_read_only(db, |conn| {
            conn.execute(
                "INSERT INTO projects (name, root_path, created_at, updated_at)
                 VALUES ('must-fail','/tmp/bad','2026-01-01','2026-01-01')",
                [],
            )?;
            Ok(())
        })
        .await;
        assert!(
            write_result.is_err(),
            "write on read-only connection must fail"
        );

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    #[tokio::test]
    async fn run_concurrent_rw_persists_insight_and_opportunity_caches_for_file_dbs() {
        let path =
            std::env::temp_dir().join(format!("palinex_rw_cache_test_{}.db", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));

        let db = Database::open(&path).unwrap();
        let range = DateRange::resolve(None, None, None);

        // `/api/insights` runs on a dedicated read-write WAL connection and
        // must persist its cache rows instead of failing with
        // "attempt to write a readonly database".
        let findings: Vec<_> = run_concurrent_rw(db.clone(), {
            let range = range.clone();
            move |conn| insights::get_insights(conn, &range, &insights::InsightFilter::default())
        })
        .await
        .unwrap();
        assert!(findings.is_empty(), "empty db must yield zero findings");

        // `/api/opportunities` must succeed the same way.
        let opportunities = run_concurrent_rw(db.clone(), {
            let range = range.clone();
            move |conn| {
                opportunities::get_opportunities(
                    conn,
                    &range,
                    &opportunities::OpportunityFilter {
                        project_id: None,
                        source: None,
                    },
                )
            }
        })
        .await
        .unwrap();
        assert!(
            opportunities.opportunities.is_empty(),
            "empty db must yield zero opportunities"
        );

        // The cache rows were written through the dedicated connection and
        // must be visible to a fresh read-only connection.
        let check = db.read_conn().unwrap();
        let insight_cache: i64 = check
            .query_row("SELECT COUNT(*) FROM insight_cache_entries", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(
            insight_cache >= 1,
            "expected persisted insight cache rows, got {insight_cache}"
        );
        let opportunity_cache: i64 = check
            .query_row("SELECT COUNT(*) FROM opportunity_cache_entries", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(
            opportunity_cache >= 1,
            "expected persisted opportunity cache rows, got {opportunity_cache}"
        );

        // A second pass must hit the persisted caches and still succeed.
        let _again: Vec<_> = run_concurrent_rw(db.clone(), {
            let range = range.clone();
            move |conn| insights::get_insights(conn, &range, &insights::InsightFilter::default())
        })
        .await
        .unwrap();

        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }
}
