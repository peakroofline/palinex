//! Calls to the API inside this process. The Rune app uses the same routes as
//! the dashboard, but without a socket, HTTP parsing or a webview.

use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};

use anyhow::Result;
use axum::body::{to_bytes, Body, Bytes};
use axum::http::{header, Method, Request};
use axum::Router;
use tower::ServiceExt;

use crate::config::AppConfig;
use crate::database::Database;
use crate::engine::{app, queue::Writer};
use crate::server::{build_router, AppState, ScanRuntimeStatus};

/// The status code and the body.
pub async fn call(router: Router, method: Method, path: &str, body: Option<Vec<u8>>) -> (u16, Bytes) {
    let (status, bytes, _) = call_report(router, method, path, body).await;
    (status, bytes)
}

/// As `call`. The last value is true when the answer is an older report and
/// the same path with `fresh=1` gives the new one (see `reports.rs`).
pub async fn call_report(
    router: Router,
    method: Method,
    path: &str,
    body: Option<Vec<u8>>,
) -> (u16, Bytes, bool) {
    let mut request = Request::builder().method(method).uri(path);
    if body.is_some() {
        request = request.header(header::CONTENT_TYPE, "application/json");
    }
    let request = match request.body(body.map_or_else(Body::empty, Body::from)) {
        Ok(request) => request,
        Err(e) => return (400, Bytes::from(e.to_string()), false),
    };
    let answer = match router.oneshot(request).await {
        Ok(answer) => answer,
        Err(never) => match never {},
    };
    let status = answer.status().as_u16();
    let older = answer.headers().contains_key("x-palinex-older");
    match to_bytes(answer.into_body(), usize::MAX).await {
        Ok(bytes) => (status, bytes, older),
        Err(e) => (500, Bytes::from(e.to_string()), false),
    }
}

/// The API over one database file, without a server, a scan or log watching.
/// For previews, tests and benchmarks. Needs a running tokio runtime.
pub fn router_for(database: &Path) -> Result<Router> {
    let db = Database::open(database)?;
    let config = AppConfig::default();
    let scan_status = Arc::new(Mutex::new(ScanRuntimeStatus::default()));
    let writer = Writer::start(db.clone(), config.clone(), scan_status.clone(), None);
    let state = Arc::new(AppState {
        db,
        fireworks_client: Arc::new(RwLock::new(config.fireworks.client())),
        config,
        scan_status,
        writer,
    });
    Ok(build_router(state).merge(app::routes(None)))
}
