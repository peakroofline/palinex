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
    cancel_run, get_ab_run_detail, get_run_detail, list_ab_runs, list_runs, start_ab_run,
    start_arena_run, AbRunError, ArenaRun, ArenaRunDetail, ContextAbRunDetail, ContextAbRunSummary,
    FireworksArenaProvider, StartArenaRequest,
};
use super::schema::{
    Benchmark, BenchmarkDetail, FromSessionRequest, GenerateNlRequest, ImportBenchmarkResponse,
    StartContextAbRequest, ValidateBenchmarkResponse,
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
