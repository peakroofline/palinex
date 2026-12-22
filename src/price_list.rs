//! Keeps the model price list up to date.
//!
//! Once a day, and when a scan finds a model without a price, Palinex
//! downloads LiteLLM's public price list. The request is the same for every
//! user: it does not name a model, an agent or the user. Without a network the
//! newest list on this computer stays in use.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::config::AppConfig;
use crate::rates;
use crate::server::AppState;

const URL: &str =
    "https://raw.githubusercontent.com/BerriAI/litellm/main/model_prices_and_context_window.json";
const HOUR_MS: i64 = 3_600_000;
/// The list is about 7 MB. Anything much larger is not the list.
const MAX_BYTES: usize = 64 << 20;

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct SavedList {
    pub fetched_at_ms: i64,
    #[serde(default)]
    etag: Option<String>,
    /// Models without a price at the last download. Only a new one is a
    /// reason to download again before the day is over.
    #[serde(default)]
    unpriced: BTreeSet<String>,
    pub document: Value,
}

fn path() -> Option<PathBuf> {
    let database = crate::database::default_db_path().ok()?;
    Some(database.with_file_name("model-prices.json.zst"))
}

/// The list from the last download.
pub fn saved() -> Option<SavedList> {
    let bytes = zstd::decode_all(std::fs::File::open(path()?).ok()?).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn save(list: &SavedList) -> Result<()> {
    let path = path().context("no app data folder")?;
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    // Written in full first, so that a stop halfway leaves the old list.
    let part = path.with_extension("part");
    std::fs::write(&part, zstd::encode_all(&*serde_json::to_vec(list)?, 9)?)?;
    std::fs::rename(&part, &path)?;
    Ok(())
}

/// Only the fields that set a price. The full list is 20 times larger.
fn reduce(document: &Value) -> Value {
    let keep = |key: &str| {
        key.starts_with("input_cost_per_token")
            || key.starts_with("output_cost_per_token")
            || key.starts_with("cache_read_input_token_cost")
            || key.starts_with("cache_creation_input_token_cost")
            || ["fast", "alias_of", "provider_specific_entry"].contains(&key)
    };
    let models = document.as_object().into_iter().flatten();
    Value::Object(
        models
            .filter_map(|(name, entry)| {
                let entry: Map<String, Value> = entry
                    .as_object()?
                    .iter()
                    .filter(|(key, _)| keep(key))
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                (!entry.is_empty()).then(|| (name.clone(), Value::Object(entry)))
            })
            .collect(),
    )
}

/// Models that have tokens but no price.
fn unpriced_models(conn: &Connection) -> rusqlite::Result<BTreeSet<String>> {
    conn.prepare(
        "SELECT DISTINCT model FROM model_usage
         WHERE pricing_status = 'unknown_model'
           AND input_tokens + output_tokens + cache_read_tokens + cache_write_tokens > 0",
    )?
    .query_map([], |r| r.get(0))?
    .collect()
}

fn is_due(
    now_ms: i64,
    list_ms: i64,
    known: &BTreeSet<String>,
    unpriced: &BTreeSet<String>,
) -> bool {
    let age = now_ms - list_ms;
    age >= 24 * HOUR_MS || (age >= HOUR_MS && !unpriced.is_subset(known))
}

/// Automatic downloads are on, unless the user turned them off.
fn is_enabled() -> bool {
    let off = std::env::var("PALINEX_PRICE_UPDATE").is_ok_and(|v| v == "off");
    !off && AppConfig::load().is_ok_and(|c| c.prices.auto_update)
}

/// Download the list and use it. Returns whether any price changed.
async fn download(unpriced: BTreeSet<String>) -> Result<bool> {
    let before = saved();
    let client = reqwest::Client::builder()
        .user_agent("palinex")
        .timeout(Duration::from_secs(60))
        .build()?;
    let mut request = client.get(URL);
    if let Some(etag) = before.as_ref().and_then(|l| l.etag.as_deref()) {
        request = request.header("If-None-Match", etag);
    }
    let mut response = request.send().await?.error_for_status()?;
    let etag = response
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let mut list = match before {
        Some(list) if response.status() == reqwest::StatusCode::NOT_MODIFIED => list,
        _ => {
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                bytes.extend_from_slice(&chunk);
                if bytes.len() > MAX_BYTES {
                    bail!("the price list is too large");
                }
            }
            SavedList {
                document: reduce(&serde_json::from_slice(&bytes)?),
                etag,
                ..Default::default()
            }
        }
    };
    list.fetched_at_ms = chrono::Utc::now().timestamp_millis();
    list.unpriced = unpriced;
    let changed = rates::replace(&list.document, list.fetched_at_ms)?;
    save(&list)?;
    Ok(changed)
}

/// Download the list if it is time. A failure is not an error for the caller:
/// the list on this computer stays in use.
pub async fn update_if_due(unpriced: BTreeSet<String>) {
    let known = saved().map(|l| l.unpriced).unwrap_or_default();
    let now = chrono::Utc::now().timestamp_millis();
    if !is_enabled() || !is_due(now, rates::list_time_ms(), &known, &unpriced) {
        return;
    }
    if let Err(e) = download(unpriced).await {
        eprintln!("Model prices were not updated: {e}");
    }
}

/// Check every ten minutes while Palinex runs.
pub fn spawn_updates(state: Arc<AppState>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let unpriced =
                crate::server::run_read_only(state.db.clone(), |conn| Ok(unpriced_models(conn)?))
                    .await
                    .unwrap_or_default();
            update_if_due(unpriced).await;
            reprice(&state).await;
            tokio::time::sleep(Duration::from_secs(600)).await;
        }
    })
}

/// Apply new prices to stored usage. A running scan does this at its end.
async fn reprice(state: &AppState) {
    if state.scan_status.lock().unwrap().scanning {
        return;
    }
    let result = state.writer.run(|db| {
        let mut conn = db.concurrent_rw_conn()?;
        let changed = crate::pricing::refresh_stale_pricing(&mut conn)?.is_some();
        if changed {
            crate::insights::invalidate_cache(&conn)?;
        }
        Ok(changed)
    });
    match result.await {
        Ok(true) => state.writer.changes.add_everything(),
        Ok(false) => {}
        Err(e) => eprintln!("Stored costs were not updated: {e}"),
    }
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/api/settings/prices", get(api_get).post(api_save))
}

#[derive(Deserialize, Default)]
struct SaveRequest {
    #[serde(default)]
    auto_update: Option<bool>,
    /// Download the list now.
    #[serde(default)]
    update: bool,
}

async fn describe(state: &AppState) -> Response {
    let unpriced =
        crate::server::run_read_only(state.db.clone(), |conn| Ok(unpriced_models(conn)?))
            .await
            .unwrap_or_default();
    let time = chrono::DateTime::from_timestamp_millis(rates::list_time_ms());
    Json(json!({
        "auto_update": is_enabled(),
        "updated_at": time.map(|t| t.to_rfc3339()),
        "models": rates::table().len(),
        "unpriced": unpriced,
    }))
    .into_response()
}

async fn api_get(State(state): State<Arc<AppState>>) -> Response {
    describe(&state).await
}

async fn api_save(State(state): State<Arc<AppState>>, Json(req): Json<SaveRequest>) -> Response {
    let error = |status: StatusCode, message: String| {
        (status, Json(json!({ "error": message }))).into_response()
    };
    if let Some(on) = req.auto_update {
        // A config that cannot be read must not be replaced by an empty one.
        let saved = AppConfig::load().and_then(|mut config| {
            config.prices.auto_update = on;
            config.save()
        });
        if let Err(e) = saved {
            return error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string());
        }
    }
    if req.update {
        if state.demo_mode {
            return error(
                StatusCode::BAD_REQUEST,
                "The demo does not download prices.".to_string(),
            );
        }
        let unpriced =
            crate::server::run_read_only(state.db.clone(), |conn| Ok(unpriced_models(conn)?))
                .await
                .unwrap_or_default();
        if let Err(e) = download(unpriced).await {
            return error(StatusCode::BAD_GATEWAY, format!("No new prices: {e}"));
        }
        reprice(&state).await;
    }
    describe(&state).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_unpriced_model_brings_the_next_download_forward() {
        let set = |names: &[&str]| names.iter().map(|n| n.to_string()).collect();
        let (none, old, new): (BTreeSet<_>, BTreeSet<_>, BTreeSet<_>) = (
            set(&[]),
            set(&["private"]),
            set(&["private", "released-today"]),
        );
        assert!(!is_due(23 * HOUR_MS, 0, &none, &none));
        assert!(is_due(24 * HOUR_MS, 0, &none, &none));
        // A model that the last list did not have either changes nothing.
        assert!(!is_due(2 * HOUR_MS, 0, &old, &old));
        assert!(is_due(2 * HOUR_MS, 0, &old, &new));
        assert!(!is_due(HOUR_MS / 2, 0, &old, &new));
    }

    #[test]
    fn the_saved_list_keeps_every_field_that_sets_a_price() {
        let full = json!({
            "sample_spec": {"mode": "chat"},
            "m": {
                "input_cost_per_token": 1e-6, "output_cost_per_token": 5e-6,
                "input_cost_per_token_above_200k_tokens": 2e-6,
                "input_cost_per_token_priority": 3e-6,
                "cache_creation_input_token_cost_above_1hr": 4e-6,
                "provider_specific_entry": {"fast": 2.0},
                "supports_vision": true, "max_tokens": 5
            },
            "n": {"alias_of": "m"}
        });
        let small = reduce(&full);
        assert!(small.get("sample_spec").is_none());
        assert!(small["m"].get("supports_vision").is_none());
        assert_eq!(rates::version_of(&small), rates::version_of(&full));
        assert!(rates::version_of(&small).is_some());
    }
}
