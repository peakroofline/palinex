//! The Fireworks key and model that the user saves in Settings.

use crate::config::{AppConfig, OpenRouterConfig};
use crate::server::AppState;
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::json;
use std::sync::Arc;

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/settings/fireworks", get(api_get).post(api_save))
        .route("/api/settings/fireworks/test", post(api_test))
}

#[derive(Deserialize, Default)]
struct SaveRequest {
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    clear_api_key: bool,
    #[serde(default)]
    model: Option<String>,
}

#[derive(Deserialize, Default)]
struct TestRequest {
    #[serde(default)]
    api_key: Option<String>,
}

fn filled(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_string)
}

fn error(status: StatusCode, message: String) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// The settings, without the key itself.
fn describe(config: &AppConfig) -> Response {
    let client = config.fireworks.client();
    Json(json!({
        "configured": client.is_configured(),
        "masked_key": client.api_key.as_deref().map(OpenRouterConfig::mask_api_key),
        "source": config.fireworks.key_source(),
        "model": client.config.model,
        "config_path": AppConfig::config_path().map(|p| p.display().to_string()),
    }))
    .into_response()
}

async fn api_get() -> Response {
    describe(&AppConfig::load().unwrap_or_default())
}

async fn api_save(State(state): State<Arc<AppState>>, Json(req): Json<SaveRequest>) -> Response {
    // A config that cannot be read must not be replaced by an empty one.
    let mut config = match AppConfig::load() {
        Ok(config) => config,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    };
    if req.clear_api_key {
        config.fireworks.api_key = None;
    } else if let Some(key) = filled(req.api_key.as_deref()) {
        config.fireworks.api_key = Some(key);
    }
    if req.model.is_some() {
        config.fireworks.model = filled(req.model.as_deref());
    }
    if let Err(e) = config.save() {
        return error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("failed to save Fireworks settings: {e}"),
        );
    }
    *state.fireworks_client.write().unwrap() = config.fireworks.client();
    describe(&config)
}

/// Check a key by listing its models. This costs nothing.
async fn api_test(State(state): State<Arc<AppState>>, Json(req): Json<TestRequest>) -> Response {
    let mut client = state.fireworks();
    if let Some(key) = filled(req.api_key.as_deref()) {
        client.api_key = Some(key);
    }
    if !client.is_configured() {
        return Json(json!({ "ok": false, "error": "Enter a Fireworks API key first." }))
            .into_response();
    }
    match client.list_models().await {
        Ok(models) => Json(json!({ "ok": true, "models": models.len() })).into_response(),
        Err(e) => {
            let rejected = e
                .downcast_ref::<reqwest::Error>()
                .and_then(|e| e.status())
                .is_some_and(|s| s == 401 || s == 403);
            let message = if rejected {
                "Fireworks did not accept this key.".to_string()
            } else {
                format!("Could not reach Fireworks: {e}")
            };
            Json(json!({ "ok": false, "error": message })).into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::config::{AppConfig, FireworksConfig};

    #[test]
    fn a_saved_key_wins_and_gets_a_model() {
        let saved = FireworksConfig {
            api_key: Some(" saved-key ".to_string()),
            model: Some("accounts/fireworks/models/glm-5p3".to_string()),
        };
        let client = saved.client();
        assert_eq!(client.api_key.as_deref(), Some("saved-key"));
        assert_eq!(
            client.config.model.as_deref(),
            Some("accounts/fireworks/models/glm-5p3")
        );
        assert_eq!(saved.key_source(), "config");

        let key_only = FireworksConfig {
            model: None,
            ..saved
        };
        assert!(key_only.client().semantic_ready());
    }

    #[test]
    fn the_config_file_keeps_both_providers() {
        let mut config = AppConfig::default();
        config.openrouter.api_key = Some("a".to_string());
        config.fireworks.api_key = Some("b".to_string());
        let read: AppConfig = toml::from_str(&toml::to_string_pretty(&config).unwrap()).unwrap();
        assert_eq!(read.openrouter.api_key.as_deref(), Some("a"));
        assert_eq!(read.fireworks.api_key.as_deref(), Some("b"));
        // Files from before this setting still load.
        assert!(toml::from_str::<AppConfig>("[openrouter]\n").is_ok());
    }
}
