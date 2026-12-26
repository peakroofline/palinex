//! What the pages and a second start of Palinex can ask of the desktop app.

use std::sync::Arc;

use anyhow::Result;
use axum::extract::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::Deserialize;
use serde_json::json;

pub trait DesktopApp: Send + Sync {
    fn open_window(&self);
    fn starts_at_sign_in(&self) -> bool;
    /// Also remembers that the user answered the question.
    fn set_start_at_sign_in(&self, on: bool) -> Result<()>;
    /// The user did not answer the question yet.
    fn asks_about_sign_in(&self) -> bool;
}

type App = Option<Arc<dyn DesktopApp>>;

#[derive(Deserialize)]
struct Change {
    start_at_sign_in: bool,
}

fn describe(app: &App) -> Response {
    Json(match app {
        Some(app) => json!({
            "desktop": true,
            "start_at_sign_in": app.starts_at_sign_in(),
            "ask_about_sign_in": app.asks_about_sign_in(),
        }),
        None => json!({ "desktop": false }),
    })
    .into_response()
}

fn change(app: &App, change: Change) -> Response {
    let Some(desktop) = app else {
        return StatusCode::NOT_FOUND.into_response();
    };
    match desktop.set_start_at_sign_in(change.start_at_sign_in) {
        Ok(()) => describe(app),
        Err(e) => {
            let error = Json(json!({ "error": e.to_string() }));
            (StatusCode::INTERNAL_SERVER_ERROR, error).into_response()
        }
    }
}

fn open_window(app: &App) -> Response {
    match app {
        Some(app) => {
            app.open_window();
            StatusCode::NO_CONTENT.into_response()
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

pub fn routes(app: App) -> Router {
    let shown = app.clone();
    let show = get(move || async move { describe(&shown) });
    let save = move |Json(body): Json<Change>| async move { change(&app, body) };
    Router::new().route("/api/app", show.post(save))
}

/// What another process can ask: whether the app runs, and its window.
pub fn routes_for_commands(app: App) -> Router {
    let shown = app.clone();
    Router::new()
        .route("/api/app", get(move || async move { describe(&shown) }))
        .route(
            "/api/app/window",
            post(move || async move { open_window(&app) }),
        )
}
