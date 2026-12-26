//! Files that the app reads through the API: an example result and a task set.

use axum::http::header;
use axum::routing::get;
use axum::Router;

static EXAMPLE_RUN: &str = include_str!("../assets/example-run.json");
pub static HARD_PYTHON_TESTS: &str = include_str!("../assets/hard-python-tests.json");

pub fn routes<S: Clone + Send + Sync + 'static>() -> Router<S> {
    let json = |text: &'static str| {
        get(move || async move { ([(header::CONTENT_TYPE, "application/json")], text) })
    };
    Router::new()
        .route("/example-run.json", json(EXAMPLE_RUN))
        .route("/hard-python-tests.json", json(HARD_PYTHON_TESTS))
}
