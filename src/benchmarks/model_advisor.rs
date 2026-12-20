//! AA-weighted model selection and corpus-aware token/cost advisor.

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::{Arc, Mutex};

use super::schema::now_rfc3339;

pub const AA_CATALOG_VERSION: &str = "aa-v5-snapshot-2026-12";
pub const AA_API_V2_CATALOG_VERSION: &str = "aa-api-v2-live";
pub const AA_API_V2_CACHE_KEY: &str = "aa_api_v2_models";
pub const AA_API_V2_TTL_HOURS: i64 = 24;
pub const AA_API_V2_URL: &str = "https://artificialanalysis.ai/api/v2/language/models";
pub const CORPUS_COUNTS_CACHE_KEY: &str = "palinex_corpus_counts_v1";
const CORPUS_COUNTS_CACHE_PROMPT_VERSION: &str = "corpus_counts_v1";
const CORPUS_COUNTS_CACHE_MODEL: &str = "palinex";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveAaModel {
    pub model_id: String,
    pub display_name: String,
    pub provider_family: String,
    pub open_weight: bool,
    pub aa_intelligence_index: f64,
    pub aa_coding_index: f64,
    pub input_usd_per_m: f64,
    pub output_usd_per_m: f64,
    pub fireworks_available: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct LiveAaCacheEntry {
    fetched_at: String,
    models: Vec<LiveAaModel>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SyncAaResponse {
    pub catalog_version: String,
    pub source: String,
    pub models_count: usize,
    pub cached_at: String,
}

fn bundled_catalog() -> Vec<LiveAaModel> {
    AA_CATALOG
        .iter()
        .map(|m| LiveAaModel {
            model_id: m.model_id.to_string(),
            display_name: m.display_name.to_string(),
            provider_family: m.provider_family.to_string(),
            open_weight: m.open_weight,
            aa_intelligence_index: m.aa_intelligence_index,
            aa_coding_index: m.aa_coding_index,
            input_usd_per_m: m.input_usd_per_m,
            output_usd_per_m: m.output_usd_per_m,
            fireworks_available: m.fireworks_available,
        })
        .collect()
}

fn parse_f64_value(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn first_f64(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|key| parse_f64_value(obj.get(*key)))
}

fn first_string(obj: &serde_json::Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        obj.get(*key)
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

fn provider_family_from_model(obj: &serde_json::Map<String, Value>) -> String {
    if let Some(value) = obj.get("model_creator").or_else(|| obj.get("provider")) {
        if let Some(name) = value
            .get("name")
            .or_else(|| value.get("slug"))
            .and_then(|v| v.as_str())
        {
            if !name.trim().is_empty() {
                return name.trim().to_ascii_lowercase();
            }
        }
        if let Some(name) = value.as_str() {
            if !name.trim().is_empty() {
                return name.trim().to_ascii_lowercase();
            }
        }
    }
    first_string(obj, &["provider_family", "creator", "organization"])
        .unwrap_or_else(|| "unknown".to_string())
        .to_ascii_lowercase()
}

/// Parse Artificial Analysis API v2 language model payloads into a normalized
/// catalog. Supports common key variants used by the public v2 endpoint.
pub fn parse_aa_api_v2_payload(payload: &Value) -> Result<Vec<LiveAaModel>> {
    let items = payload
        .get("models")
        .and_then(|v| v.as_array())
        .or_else(|| payload.get("data").and_then(|v| v.as_array()))
        .or_else(|| payload.as_array())
        .ok_or_else(|| anyhow!("AA API payload does not contain a models array"))?;
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for item in items {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(model_id) = first_string(obj, &["id", "slug", "model_id", "model"]) else {
            continue;
        };
        if !seen.insert(model_id.clone()) {
            continue;
        }
        let display_name = first_string(obj, &["name", "display_name", "model_name"])
            .unwrap_or_else(|| model_id.clone());
        let intelligence = first_f64(
            obj,
            &[
                "artificial_analysis_intelligence_index",
                "aa_intelligence_index",
                "intelligence_index",
                "intelligence",
            ],
        );
        let coding = first_f64(
            obj,
            &[
                "artificial_analysis_coding_index",
                "aa_coding_index",
                "coding_index",
                "coding",
            ],
        );
        if intelligence.is_none() && coding.is_none() {
            continue;
        }
        let pricing = obj.get("pricing").and_then(|v| v.as_object());
        let input_price = pricing
            .and_then(|p| {
                first_f64(
                    p,
                    &[
                        "input",
                        "input_price",
                        "price_1m_input_tokens",
                        "input_usd_per_million",
                    ],
                )
            })
            .or_else(|| {
                first_f64(
                    obj,
                    &[
                        "input_price",
                        "input_usd_per_m",
                        "input_usd_per_million",
                        "input_cost_per_million",
                    ],
                )
            })
            .unwrap_or(0.0);
        let output_price = pricing
            .and_then(|p| {
                first_f64(
                    p,
                    &[
                        "output",
                        "output_price",
                        "price_1m_output_tokens",
                        "output_usd_per_million",
                    ],
                )
            })
            .or_else(|| {
                first_f64(
                    obj,
                    &[
                        "output_price",
                        "output_usd_per_m",
                        "output_usd_per_million",
                        "output_cost_per_million",
                    ],
                )
            })
            .unwrap_or(0.0);
        let open_weight = obj
            .get("open_weights")
            .or_else(|| obj.get("open_weight"))
            .or_else(|| obj.get("is_open_weights"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let fireworks_available = obj
            .get("fireworks_available")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        out.push(LiveAaModel {
            model_id,
            display_name,
            provider_family: provider_family_from_model(obj),
            open_weight,
            aa_intelligence_index: intelligence.unwrap_or(0.0),
            aa_coding_index: coding.unwrap_or(0.0),
            input_usd_per_m: input_price.max(0.0),
            output_usd_per_m: output_price.max(0.0),
            fireworks_available,
        });
    }
    if out.is_empty() {
        return Err(anyhow!("AA API payload contained no usable model entries"));
    }
    Ok(out)
}

pub fn store_live_aa_cache(
    conn: &Connection,
    models: &[LiveAaModel],
    fetched_at: &str,
) -> Result<()> {
    let entry = LiveAaCacheEntry {
        fetched_at: fetched_at.to_string(),
        models: models.to_vec(),
    };
    let result_json = serde_json::to_string(&entry)?;
    conn.execute(
        "INSERT INTO analysis_cache (content_hash, prompt_version, model, result_json, created_at)
         VALUES (?1, 'aa_api_v2', 'artificial_analysis_v2', ?2, ?3)
         ON CONFLICT(content_hash) DO UPDATE SET
            prompt_version = excluded.prompt_version,
            model = excluded.model,
            result_json = excluded.result_json,
            created_at = excluded.created_at",
        params![AA_API_V2_CACHE_KEY, result_json, fetched_at],
    )?;
    Ok(())
}

fn load_live_aa_cache_entry(conn: &Connection) -> Option<LiveAaCacheEntry> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT result_json FROM analysis_cache WHERE content_hash = ?1",
            params![AA_API_V2_CACHE_KEY],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    let entry = raw.and_then(|raw| serde_json::from_str::<LiveAaCacheEntry>(&raw).ok())?;
    let fetched = DateTime::parse_from_rfc3339(&entry.fetched_at)
        .ok()?
        .with_timezone(&Utc);
    let age = Utc::now().signed_duration_since(fetched);
    if age.num_hours() >= AA_API_V2_TTL_HOURS {
        return None;
    }
    if entry.models.is_empty() {
        return None;
    }
    Some(entry)
}

pub fn load_live_aa_catalog(conn: &Connection) -> Option<Vec<LiveAaModel>> {
    load_live_aa_cache_entry(conn).map(|entry| entry.models)
}

/// Fetch the live Artificial Analysis v2 model catalog and cache it in SQLite
/// for 24 hours. Never called unless explicitly requested by the API.
pub async fn sync_aa_api_v2(db: Arc<Mutex<Connection>>) -> Result<SyncAaResponse> {
    let api_key = std::env::var("ARTIFICIAL_ANALYSIS_API_KEY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            anyhow!(
                "ARTIFICIAL_ANALYSIS_API_KEY is not configured; using bundled AA v5.0 reference catalog"
            )
        })?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()?;
    let response = client
        .get(AA_API_V2_URL)
        .header("x-api-key", api_key)
        .send()
        .await
        .map_err(|_| anyhow!("Artificial Analysis API request failed"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(anyhow!(
            "Artificial Analysis API returned HTTP {}",
            status.as_u16()
        ));
    }
    let payload: Value = response
        .json()
        .await
        .map_err(|_| anyhow!("Artificial Analysis API returned invalid JSON"))?;
    let models = parse_aa_api_v2_payload(&payload)?;
    let now = now_rfc3339();
    {
        let conn = db
            .lock()
            .map_err(|_| anyhow!("database lock poisoned while caching AA catalog"))?;
        store_live_aa_cache(&conn, &models, &now)?;
    }
    Ok(SyncAaResponse {
        catalog_version: AA_API_V2_CATALOG_VERSION.to_string(),
        source: "artificial_analysis_api_v2".to_string(),
        models_count: models.len(),
        cached_at: now,
    })
}

#[derive(Debug, Clone)]
pub struct AaModel {
    pub model_id: &'static str,
    pub display_name: &'static str,
    pub provider_family: &'static str,
    pub open_weight: bool,
    pub aa_intelligence_index: f64,
    pub aa_coding_index: f64,
    pub input_usd_per_m: f64,
    pub output_usd_per_m: f64,
    pub fireworks_available: bool,
}

/// Snapshot reference catalog calibrated to Artificial Analysis Intelligence
/// Index v5.0+ and December 2026 Fireworks AI serverless pricing.
/// Scores are labeled snapshot references and are not live provider measurements.
pub const AA_CATALOG: &[AaModel] = &[
    AaModel {
        model_id: "claude-fable-5.2-max",
        display_name: "Claude Fable 5.2 (Max)",
        provider_family: "anthropic",
        open_weight: false,
        aa_intelligence_index: 65.0,
        aa_coding_index: 67.0,
        input_usd_per_m: 15.0,
        output_usd_per_m: 75.0,
        fireworks_available: false,
    },
    AaModel {
        model_id: "gpt-6.3-astra-max",
        display_name: "GPT-6.3 Astra (Max)",
        provider_family: "openai",
        open_weight: false,
        aa_intelligence_index: 64.0,
        aa_coding_index: 66.0,
        input_usd_per_m: 2.0,
        output_usd_per_m: 12.0,
        fireworks_available: false,
    },
    AaModel {
        model_id: "gemini-4-neon-xhigh",
        display_name: "Gemini 4 Neon (Xhigh)",
        provider_family: "google",
        open_weight: false,
        aa_intelligence_index: 62.0,
        aa_coding_index: 63.0,
        input_usd_per_m: 1.5,
        output_usd_per_m: 10.0,
        fireworks_available: false,
    },
    AaModel {
        model_id: "gemini-4-carbon-high",
        display_name: "Gemini 4 Carbon (High)",
        provider_family: "google",
        open_weight: false,
        aa_intelligence_index: 60.0,
        aa_coding_index: 61.0,
        input_usd_per_m: 0.75,
        output_usd_per_m: 4.5,
        fireworks_available: false,
    },
    AaModel {
        model_id: "qwen4-max",
        display_name: "Qwen 4 Max (Fireworks)",
        provider_family: "qwen",
        open_weight: true,
        aa_intelligence_index: 58.0,
        aa_coding_index: 61.0,
        input_usd_per_m: 1.5,
        output_usd_per_m: 4.5,
        fireworks_available: true,
    },
    AaModel {
        model_id: "kimi-k3.1-pro",
        display_name: "Kimi K3.1 Pro (Fireworks)",
        provider_family: "moonshot",
        open_weight: true,
        aa_intelligence_index: 57.0,
        aa_coding_index: 59.0,
        input_usd_per_m: 2.0,
        output_usd_per_m: 10.0,
        fireworks_available: true,
    },
    AaModel {
        model_id: "glm-5.3",
        display_name: "GLM-5.3 (Fireworks)",
        provider_family: "zhipu",
        open_weight: true,
        aa_intelligence_index: 56.0,
        aa_coding_index: 58.0,
        input_usd_per_m: 1.4,
        output_usd_per_m: 4.4,
        fireworks_available: true,
    },
    AaModel {
        model_id: "qwen3.8-max",
        display_name: "Qwen 3.8 Max (Fireworks)",
        provider_family: "qwen",
        open_weight: true,
        aa_intelligence_index: 55.0,
        aa_coding_index: 57.0,
        input_usd_per_m: 2.0,
        output_usd_per_m: 6.0,
        fireworks_available: true,
    },
    AaModel {
        model_id: "deepseek-v4p1-flash-1214",
        display_name: "DeepSeek V4.1 Flash (Fireworks)",
        provider_family: "deepseek",
        open_weight: true,
        aa_intelligence_index: 54.0,
        aa_coding_index: 56.0,
        input_usd_per_m: 0.3,
        output_usd_per_m: 1.2,
        fireworks_available: true,
    },
    AaModel {
        model_id: "glm-5.3-flash",
        display_name: "GLM-5.3 Flash (Fireworks)",
        provider_family: "zhipu",
        open_weight: true,
        aa_intelligence_index: 49.0,
        aa_coding_index: 50.0,
        input_usd_per_m: 0.15,
        output_usd_per_m: 0.5,
        fireworks_available: true,
    },
    AaModel {
        model_id: "cheap-tiny-8b",
        display_name: "Tiny 8B (low-AA baseline)",
        provider_family: "open",
        open_weight: true,
        aa_intelligence_index: 36.0,
        aa_coding_index: 32.0,
        input_usd_per_m: 0.05,
        output_usd_per_m: 0.15,
        fireworks_available: false,
    },
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelRecommendation {
    pub model_id: String,
    pub display_name: String,
    pub provider_family: String,
    pub open_weight: bool,
    pub aa_intelligence_index: f64,
    pub aa_coding_index: f64,
    pub input_usd_per_m: f64,
    pub output_usd_per_m: f64,
    pub blended_cost_usd_per_m: f64,
    pub score: f64,
    pub estimated_corpus_cost_usd: f64,
    pub fireworks_available: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyDriverRecommendations {
    pub best_quality: Option<ModelRecommendation>,
    pub best_value: Option<ModelRecommendation>,
    pub lowest_cost: Option<ModelRecommendation>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorpusCounts {
    pub sessions: i64,
    pub events: i64,
    pub total_event_chars: i64,
    pub naive_bruteforce_tokens: i64,
    pub verified_environments: i64,
    pub candidate_environments: i64,
}

/// Cached result of the expensive `SUM(LENGTH(content))` scan over `events`.
/// The fingerprint `(sessions, events, max_event_id)` invalidates the cache as
/// soon as sessions or events are added or removed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CorpusCountsCacheEntry {
    pub sessions: i64,
    pub events: i64,
    pub max_event_id: i64,
    pub total_event_chars: i64,
}

/// Cheap fingerprint queries that only touch indexes (never event content).
fn corpus_fingerprint(conn: &Connection) -> Result<(i64, i64, i64)> {
    conn.query_row(
        "SELECT
            (SELECT COUNT(*) FROM sessions),
            (SELECT COUNT(*) FROM events),
            COALESCE((SELECT MAX(id) FROM events), 0)",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .map_err(Into::into)
}

fn load_corpus_counts_cache(conn: &Connection) -> Option<CorpusCountsCacheEntry> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT result_json FROM analysis_cache WHERE content_hash = ?1",
            params![CORPUS_COUNTS_CACHE_KEY],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten();
    raw.and_then(|raw| serde_json::from_str::<CorpusCountsCacheEntry>(&raw).ok())
}

fn store_corpus_counts_cache(conn: &Connection, entry: &CorpusCountsCacheEntry) -> Result<()> {
    let result_json = serde_json::to_string(entry)?;
    conn.execute(
        "INSERT INTO analysis_cache (content_hash, prompt_version, model, result_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(content_hash) DO UPDATE SET
            prompt_version = excluded.prompt_version,
            model = excluded.model,
            result_json = excluded.result_json,
            created_at = excluded.created_at",
        params![
            CORPUS_COUNTS_CACHE_KEY,
            CORPUS_COUNTS_CACHE_PROMPT_VERSION,
            CORPUS_COUNTS_CACHE_MODEL,
            result_json,
            now_rfc3339()
        ],
    )?;
    Ok(())
}

/// Return `(sessions, events, total_event_chars)`, reusing the cached total
/// when the corpus fingerprint `(sessions_count, events_count, max_event_id)`
/// still matches. This keeps `GET /api/benchmarks/model-advisor` from
/// re-scanning the full `events.content` column on every click or toggle.
pub fn corpus_counts_cached(conn: &Connection) -> Result<(i64, i64, i64)> {
    let (sessions, events, max_event_id) = corpus_fingerprint(conn)?;
    if let Some(cached) = load_corpus_counts_cache(conn) {
        if cached.sessions == sessions
            && cached.events == events
            && cached.max_event_id == max_event_id
        {
            return Ok((sessions, events, cached.total_event_chars));
        }
    }
    let total_event_chars: i64 = conn.query_row(
        "SELECT COALESCE(SUM(LENGTH(COALESCE(content, ''))), 0) FROM events",
        [],
        |r| r.get(0),
    )?;
    let entry = CorpusCountsCacheEntry {
        sessions,
        events,
        max_event_id,
        total_event_chars,
    };
    // Cache persistence is best effort so read-only connections still work.
    let _ = store_corpus_counts_cache(conn, &entry);
    Ok((sessions, events, total_event_chars))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StageCostEstimate {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub total_tokens: i64,
    pub estimated_cost_usd: f64,
    pub model: Option<String>,
    pub notes: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PerModelEvalEstimate {
    pub model_id: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub total_tokens: i64,
    pub estimated_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CorpusCostEstimate {
    pub eval_mode: String,
    pub tasks: i64,
    pub deterministic_funnel: StageCostEstimate,
    pub workload_triage: StageCostEstimate,
    pub grounded_authoring_audit: StageCostEstimate,
    pub per_model_eval: StageCostEstimate,
    pub per_model_eval_breakdown: Vec<PerModelEvalEstimate>,
    pub naive_bruteforce_tokens: i64,
    pub funnel_savings_ratio_vs_naive: f64,
    pub total_recommended_tokens: i64,
    pub total_recommended_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelAdvisorResponse {
    pub catalog_version: String,
    pub generated_at: String,
    pub objective: String,
    pub eval_mode: String,
    pub tasks: i64,
    pub max_cost_usd: Option<f64>,
    pub corpus: CorpusCounts,
    pub cost_estimate: CorpusCostEstimate,
    pub triage_recommendations: Vec<ModelRecommendation>,
    pub authoring_recommendations: Vec<ModelRecommendation>,
    pub cross_family_audit_pair: Vec<ModelRecommendation>,
    pub daily_driver: DailyDriverRecommendations,
    pub notes: Vec<String>,
}

fn blended_cost(model: &LiveAaModel) -> f64 {
    (model.input_usd_per_m + model.output_usd_per_m) / 2.0
}

fn estimate_cost_usd(model: &LiveAaModel, input_tokens: i64, output_tokens: i64) -> f64 {
    ((input_tokens as f64) * model.input_usd_per_m
        + (output_tokens as f64) * model.output_usd_per_m)
        / 1_000_000.0
}

/// Minimum Artificial Analysis intelligence index for triage recommendations.
pub const TRIAGE_AA_FLOOR: f64 = 42.0;
/// Minimum Artificial Analysis coding index for authoring recommendations.
pub const AUTHORING_AA_FLOOR: f64 = 54.0;

fn triage_score(model: &LiveAaModel) -> f64 {
    if model.aa_intelligence_index < TRIAGE_AA_FLOOR {
        return 0.0;
    }
    model.aa_intelligence_index.powf(1.2) / (blended_cost(model) + 0.1).powf(0.7)
}

fn authoring_score(model: &LiveAaModel) -> f64 {
    if model.aa_coding_index < AUTHORING_AA_FLOOR {
        return 0.0;
    }
    model.aa_coding_index.powf(3.0) / (blended_cost(model) + 0.5).powf(0.3)
}

fn eval_tokens_per_task(eval_mode: &str) -> (i64, i64) {
    if eval_mode == "agentic" {
        (200_000, 10_000)
    } else {
        (15_000, 3_000)
    }
}

fn recommendation(
    model: &LiveAaModel,
    score: f64,
    tasks: i64,
    eval_mode: &str,
    reason: String,
) -> ModelRecommendation {
    let (in_per_task, out_per_task) = eval_tokens_per_task(eval_mode);
    let input_tokens = tasks.saturating_mul(in_per_task);
    let output_tokens = tasks.saturating_mul(out_per_task);
    ModelRecommendation {
        model_id: model.model_id.to_string(),
        display_name: model.display_name.to_string(),
        provider_family: model.provider_family.to_string(),
        open_weight: model.open_weight,
        aa_intelligence_index: model.aa_intelligence_index,
        aa_coding_index: model.aa_coding_index,
        input_usd_per_m: model.input_usd_per_m,
        output_usd_per_m: model.output_usd_per_m,
        blended_cost_usd_per_m: blended_cost(model),
        score,
        estimated_corpus_cost_usd: estimate_cost_usd(model, input_tokens, output_tokens),
        fireworks_available: model.fireworks_available,
        reason,
    }
}

pub fn compute_advisor(
    conn: &Connection,
    tasks: i64,
    eval_mode: &str,
    objective: &str,
    max_cost_usd: Option<f64>,
) -> Result<ModelAdvisorResponse> {
    let tasks = tasks.clamp(1, 10_000);
    let eval_mode = if eval_mode == "agentic" {
        "agentic"
    } else {
        "patch"
    }
    .to_string();
    let objective = match objective {
        "triage" => "triage",
        "daily_driver" => "daily_driver",
        _ => "authoring",
    }
    .to_string();

    let (sessions, events, total_event_chars) = corpus_counts_cached(conn)?;
    let environments_exists = crate::adapters::table_exists(conn, "environments")?;
    let (verified_environments, candidate_environments) = if environments_exists {
        let has_verified_col = crate::adapters::table_columns(conn, "environments")?
            .iter()
            .any(|c| c == "fail_to_pass_verified");
        let verified = if has_verified_col {
            conn.query_row(
                "SELECT COUNT(*) FROM environments WHERE status = 'verified' OR fail_to_pass_verified = 1",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0)
        } else {
            conn.query_row(
                "SELECT COUNT(*) FROM environments WHERE status = 'verified'",
                [],
                |r| r.get(0),
            )
            .unwrap_or(0)
        };
        let total: i64 = conn
            .query_row("SELECT COUNT(*) FROM environments", [], |r| r.get(0))
            .unwrap_or(0);
        (verified, (total - verified).max(0))
    } else {
        (0, 0)
    };
    let naive_tokens = total_event_chars / 4;
    let corpus = CorpusCounts {
        sessions,
        events,
        total_event_chars,
        naive_bruteforce_tokens: naive_tokens,
        verified_environments,
        candidate_environments,
    };

    let live_catalog = load_live_aa_catalog(conn);
    let catalog_version = if live_catalog.is_some() {
        AA_API_V2_CATALOG_VERSION.to_string()
    } else {
        AA_CATALOG_VERSION.to_string()
    };
    let catalog = live_catalog.unwrap_or_else(bundled_catalog);

    let mut triage: Vec<ModelRecommendation> = catalog
        .iter()
        .filter_map(|m| {
            let score = triage_score(m);
            if score <= 0.0 {
                return None;
            }
            Some(recommendation(
                m,
                score,
                tasks,
                &eval_mode,
                format!(
                    "AA intelligence {:.1} above floor {}; blended cost ${:.3}/M.",
                    m.aa_intelligence_index,
                    TRIAGE_AA_FLOOR,
                    blended_cost(m)
                ),
            ))
        })
        .collect();
    triage.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.model_id.cmp(&b.model_id))
    });

    let mut authoring: Vec<ModelRecommendation> = catalog
        .iter()
        .filter_map(|m| {
            let score = authoring_score(m);
            if score <= 0.0 {
                return None;
            }
            Some(recommendation(
                m,
                score,
                tasks,
                &eval_mode,
                format!(
                    "AA coding {:.1} above floor {}; blended cost ${:.3}/M.",
                    m.aa_coding_index,
                    AUTHORING_AA_FLOOR,
                    blended_cost(m)
                ),
            ))
        })
        .collect();
    authoring.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.model_id.cmp(&b.model_id))
    });

    let filter_budget = |items: Vec<ModelRecommendation>| -> Vec<ModelRecommendation> {
        match max_cost_usd {
            Some(limit) if limit.is_finite() && limit >= 0.0 => items
                .into_iter()
                .filter(|r| r.estimated_corpus_cost_usd <= limit + 1e-9)
                .collect(),
            _ => items,
        }
    };
    let triage = filter_budget(triage);
    let authoring = filter_budget(authoring);

    let cross_family: Vec<ModelRecommendation> = if let Some(first) = authoring.first() {
        let second = authoring
            .iter()
            .find(|r| r.provider_family != first.provider_family)
            .cloned();
        match second {
            Some(second) => vec![first.clone(), second],
            None => vec![first.clone()],
        }
    } else {
        Vec::new()
    };

    let mut daily_pool = authoring.clone();
    if daily_pool.is_empty() {
        daily_pool = triage.clone();
    }
    let best_quality = daily_pool
        .iter()
        .max_by(|a, b| {
            (a.aa_coding_index + a.aa_intelligence_index)
                .partial_cmp(&(b.aa_coding_index + b.aa_intelligence_index))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    b.score
                        .partial_cmp(&a.score)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        })
        .cloned();
    let best_value = daily_pool
        .iter()
        .max_by(|a, b| {
            let va =
                (a.aa_coding_index + a.aa_intelligence_index) / (a.blended_cost_usd_per_m + 0.1);
            let vb =
                (b.aa_coding_index + b.aa_intelligence_index) / (b.blended_cost_usd_per_m + 0.1);
            va.partial_cmp(&vb).unwrap_or(std::cmp::Ordering::Equal)
        })
        .cloned();
    let lowest_cost = daily_pool
        .iter()
        .min_by(|a, b| {
            a.blended_cost_usd_per_m
                .partial_cmp(&b.blended_cost_usd_per_m)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    b.aa_coding_index
                        .partial_cmp(&a.aa_coding_index)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        })
        .cloned();
    let daily_driver = DailyDriverRecommendations {
        best_quality,
        best_value,
        lowest_cost,
    };

    let triage_model = triage
        .first()
        .and_then(|r| catalog.iter().find(|m| m.model_id == r.model_id))
        .or_else(|| catalog.first());
    let authoring_model = authoring
        .first()
        .and_then(|r| catalog.iter().find(|m| m.model_id == r.model_id))
        .or_else(|| catalog.first());
    let triage_in = sessions.saturating_mul(2_500);
    let triage_out = sessions.saturating_mul(250);
    let authoring_in = tasks.saturating_mul(16_000);
    let authoring_out = tasks.saturating_mul(4_000);
    let (eval_in_per, eval_out_per) = eval_tokens_per_task(&eval_mode);
    let eval_in = tasks.saturating_mul(eval_in_per);
    let eval_out = tasks.saturating_mul(eval_out_per);

    let deterministic_funnel = StageCostEstimate {
        input_tokens: 0,
        output_tokens: 0,
        total_tokens: 0,
        estimated_cost_usd: 0.0,
        model: None,
        notes: "Stages 0-2 deterministic indexing/funnel use 0 LLM tokens.".to_string(),
    };
    let workload_triage = StageCostEstimate {
        input_tokens: triage_in,
        output_tokens: triage_out,
        total_tokens: triage_in + triage_out,
        estimated_cost_usd: triage_model
            .map(|m| estimate_cost_usd(m, triage_in, triage_out))
            .unwrap_or(0.0),
        model: triage_model.map(|m| m.model_id.to_string()),
        notes: "Optional triage: ~2,500 input / 250 output tokens per session segment.".to_string(),
    };
    let grounded_authoring_audit = StageCostEstimate {
        input_tokens: authoring_in,
        output_tokens: authoring_out,
        total_tokens: authoring_in + authoring_out,
        estimated_cost_usd: authoring_model
            .map(|m| estimate_cost_usd(m, authoring_in, authoring_out))
            .unwrap_or(0.0),
        model: authoring_model.map(|m| m.model_id.to_string()),
        notes:
            "Grounded spec authoring + adversarial audit: ~16k input / 4k output tokens per task."
                .to_string(),
    };
    let mut breakdown = Vec::new();
    for model in &catalog {
        if model.aa_coding_index < 45.0 && model.model_id == "cheap-tiny-8b" {
            // Keep low-AA reference in catalog but not in eval cost breakdown.
            continue;
        }
        breakdown.push(PerModelEvalEstimate {
            model_id: model.model_id.clone(),
            input_tokens: eval_in,
            output_tokens: eval_out,
            total_tokens: eval_in + eval_out,
            estimated_cost_usd: estimate_cost_usd(model, eval_in, eval_out),
        });
    }
    let per_model_eval = StageCostEstimate {
        input_tokens: eval_in,
        output_tokens: eval_out,
        total_tokens: eval_in + eval_out,
        estimated_cost_usd: authoring_model
            .map(|m| estimate_cost_usd(m, eval_in, eval_out))
            .unwrap_or(0.0),
        model: authoring_model.map(|m| m.model_id.to_string()),
        notes: if eval_mode == "agentic" {
            "Agentic eval: ~200k cached input / 10k output tokens per task.".to_string()
        } else {
            "Patch-mode eval: ~15k input / 3k output tokens per task.".to_string()
        },
    };
    let total_recommended_tokens = workload_triage.total_tokens
        + grounded_authoring_audit.total_tokens
        + per_model_eval.total_tokens;
    let total_recommended_cost_usd = workload_triage.estimated_cost_usd
        + grounded_authoring_audit.estimated_cost_usd
        + per_model_eval.estimated_cost_usd;
    let funnel_savings_ratio_vs_naive = if total_recommended_tokens > 0 {
        naive_tokens as f64 / total_recommended_tokens as f64
    } else {
        0.0
    };

    let catalog_note = if catalog_version == AA_API_V2_CATALOG_VERSION {
        "Live Artificial Analysis API v2 catalog cached in analysis_cache (24h TTL).".to_string()
    } else {
        format!("Catalog {AA_CATALOG_VERSION} uses Artificial Analysis v5.0 reference scores and Dec 2026 Fireworks serverless list prices (Flex/Spot batch tiers cut Fireworks rates by ~50%).")
    };
    Ok(ModelAdvisorResponse {
        catalog_version: catalog_version.clone(),
        generated_at: now_rfc3339(),
        objective,
        eval_mode: eval_mode.clone(),
        tasks,
        max_cost_usd,
        corpus,
        cost_estimate: CorpusCostEstimate {
            eval_mode: if eval_mode == "agentic" {
                "agentic".to_string()
            } else {
                "patch".to_string()
            },
            tasks,
            deterministic_funnel,
            workload_triage,
            grounded_authoring_audit,
            per_model_eval,
            per_model_eval_breakdown: breakdown,
            naive_bruteforce_tokens: naive_tokens,
            funnel_savings_ratio_vs_naive,
            total_recommended_tokens,
            total_recommended_cost_usd,
        },
        triage_recommendations: triage,
        authoring_recommendations: authoring,
        cross_family_audit_pair: cross_family,
        daily_driver,
        notes: vec![
            catalog_note,
            "Deterministic funnel stages 0-2 consume 0 model tokens; token savings are contrasted with naive full-transcript reading.".to_string(),
            "Scores use blended cost = (input_usd_per_m + output_usd_per_m) / 2.".to_string(),
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn test_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        for sql in [
            include_str!("../../migrations/001_initial.sql"),
            include_str!("../../migrations/007_benchmarks_arena.sql"),
            include_str!("../../migrations/008_environments_lab.sql"),
            include_str!("../../migrations/010_executable_benchmarks.sql"),
            include_str!("../../migrations/011_perf_indexes.sql"),
        ] {
            conn.execute_batch(sql).unwrap();
        }
        crate::database::ensure_environment_execution_columns(&conn).unwrap();
        conn
    }

    fn explain_plan(conn: &Connection, sql: &str) -> Vec<String> {
        conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
            .unwrap()
            .query_map([], |r| r.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    }

    #[test]
    fn authoring_ranks_high_coding_models_and_pairs_cross_family() {
        let conn = test_conn();
        conn.execute(
            "INSERT INTO sessions (id, source_name, primary_model, started_at) VALUES ('s1','claude_code','gpt-5','2026-01-01T10:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events (session_id, seq, role, event_type, content) VALUES ('s1',1,'user','message','hello world transcript content')",
            [],
        )
        .unwrap();
        let response = compute_advisor(&conn, 50, "patch", "authoring", None).unwrap();
        assert!(!response.authoring_recommendations.is_empty());
        let top = &response.authoring_recommendations[0];
        assert!(top.aa_coding_index >= AUTHORING_AA_FLOOR);
        assert!(response
            .authoring_recommendations
            .iter()
            .all(|r| r.aa_coding_index >= AUTHORING_AA_FLOOR));
        assert!(!response
            .authoring_recommendations
            .iter()
            .any(|r| r.model_id == "cheap-tiny-8b" || r.model_id == "glm-5.3-flash"));
        assert!(response.cross_family_audit_pair.len() >= 2);
        assert_ne!(
            response.cross_family_audit_pair[0].provider_family,
            response.cross_family_audit_pair[1].provider_family
        );
        assert!(response
            .triage_recommendations
            .iter()
            .all(|r| r.aa_intelligence_index >= TRIAGE_AA_FLOOR));
        assert_eq!(response.cost_estimate.deterministic_funnel.total_tokens, 0);
        assert_eq!(
            response
                .cost_estimate
                .deterministic_funnel
                .estimated_cost_usd,
            0.0
        );
        assert_eq!(response.corpus.naive_bruteforce_tokens, 31 / 4);
        assert!(response.cost_estimate.total_recommended_tokens > 0);
        assert!(response.cost_estimate.total_recommended_cost_usd >= 0.0);
        assert!(response.cost_estimate.funnel_savings_ratio_vs_naive > 0.0);
        assert!(response.daily_driver.best_quality.is_some());
        assert!(response.daily_driver.best_value.is_some());
        assert!(response.daily_driver.lowest_cost.is_some());
    }

    #[test]
    fn recommendation_reason_interpolates_actual_floor_constants() {
        let conn = test_conn();
        let response = compute_advisor(&conn, 10, "patch", "authoring", None).unwrap();
        assert!(!response.authoring_recommendations.is_empty());
        assert!(response.authoring_recommendations.iter().all(|r| r
            .reason
            .contains(&format!("above floor {}", AUTHORING_AA_FLOOR))));
        assert!(response
            .authoring_recommendations
            .iter()
            .all(|r| !r.reason.contains("floor 62")));
        assert!(!response.triage_recommendations.is_empty());
        assert!(response.triage_recommendations.iter().all(|r| r
            .reason
            .contains(&format!("above floor {}", TRIAGE_AA_FLOOR))));
    }

    #[test]
    fn advisor_glm_flash_pricing_matches_static_price_table() {
        let catalog = bundled_catalog();
        let glm_flash = catalog
            .iter()
            .find(|m| m.model_id == "glm-5.3-flash")
            .expect("glm-5.3-flash in bundled catalog");
        assert!((glm_flash.input_usd_per_m - 0.15).abs() < 1e-9);
        assert!((glm_flash.output_usd_per_m - 0.50).abs() < 1e-9);
        let estimate =
            crate::pricing::estimate_cost_usd(&glm_flash.model_id, 1_000_000, 1_000_000, 0, 0);
        assert_eq!(estimate.matched_rule, "glm_flash");
        let expected = glm_flash.input_usd_per_m + glm_flash.output_usd_per_m;
        assert!((estimate.cost_usd.unwrap() - expected).abs() < 1e-9);
    }

    #[test]
    fn cost_estimator_scales_with_tasks_and_mode_and_respects_budget_filter() {
        let conn = test_conn();
        let patch = compute_advisor(&conn, 10, "patch", "daily_driver", None).unwrap();
        let agentic = compute_advisor(&conn, 10, "agentic", "daily_driver", None).unwrap();
        assert_eq!(patch.cost_estimate.per_model_eval.input_tokens, 150_000);
        assert_eq!(agentic.cost_estimate.per_model_eval.input_tokens, 2_000_000);
        assert!(patch.cost_estimate.total_recommended_tokens > 0);
        assert!(!patch.cost_estimate.per_model_eval_breakdown.is_empty());
        assert!(patch
            .cost_estimate
            .per_model_eval_breakdown
            .iter()
            .all(|m| m.estimated_cost_usd >= 0.0));
        let tiny_budget = compute_advisor(&conn, 10, "patch", "authoring", Some(0.0001)).unwrap();
        assert!(tiny_budget.authoring_recommendations.is_empty());
    }

    #[test]
    fn aa_api_v2_parser_and_cache_switch_catalog_with_ttl() {
        let payload = serde_json::json!({
            "models": [
                {
                    "id": "live-model-a",
                    "name": "Live Model A",
                    "model_creator": {"name": "Anthropic"},
                    "artificial_analysis_intelligence_index": 88.5,
                    "artificial_analysis_coding_index": 90.2,
                    "pricing": {"input": 2.0, "output": 8.0},
                    "open_weights": false
                },
                {
                    "slug": "live-model-b",
                    "display_name": "Live Model B",
                    "provider": {"name": "Open"},
                    "aa_intelligence_index": 55,
                    "aa_coding_index": 60,
                    "pricing": {"input_price": 0.5, "output_price": 1.5},
                    "open_weights": true
                },
                {"name": "missing id and scores"}
            ]
        });
        let models = parse_aa_api_v2_payload(&payload).unwrap();
        assert_eq!(models.len(), 2);
        assert_eq!(models[0].model_id, "live-model-a");
        assert_eq!(models[0].provider_family, "anthropic");
        assert!((models[0].aa_coding_index - 90.2).abs() < 1e-9);
        assert!((models[0].input_usd_per_m - 2.0).abs() < 1e-9);
        assert_eq!(models[1].model_id, "live-model-b");
        assert!(models[1].open_weight);
        assert!((models[1].output_usd_per_m - 1.5).abs() < 1e-9);

        let conn = test_conn();
        let now = now_rfc3339();
        store_live_aa_cache(&conn, &models, &now).unwrap();
        assert_eq!(load_live_aa_catalog(&conn).unwrap().len(), 2);
        let live = compute_advisor(&conn, 10, "patch", "authoring", None).unwrap();
        assert_eq!(live.catalog_version, AA_API_V2_CATALOG_VERSION);
        assert_eq!(live.authoring_recommendations[0].model_id, "live-model-a");
        assert!(live.notes[0].contains("Live Artificial Analysis"));

        store_live_aa_cache(&conn, &models, "2020-01-01T00:00:00Z").unwrap();
        assert!(load_live_aa_catalog(&conn).is_none());
        let bundled = compute_advisor(&conn, 10, "patch", "authoring", None).unwrap();
        assert_eq!(bundled.catalog_version, AA_CATALOG_VERSION);
    }

    #[test]
    fn corpus_counts_cache_is_reused_and_invalidated_by_new_events() {
        let conn = test_conn();
        conn.execute(
            "INSERT INTO sessions (id, source_name, primary_model, started_at) VALUES ('s1','claude_code','gpt-5','2026-01-01T10:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events (session_id, seq, role, event_type, content) VALUES ('s1',1,'user','message','hello world')",
            [],
        )
        .unwrap();

        // Cold call scans the corpus and stores the fingerprint-keyed cache.
        let first = compute_advisor(&conn, 10, "patch", "authoring", None).unwrap();
        assert_eq!(first.corpus.sessions, 1);
        assert_eq!(first.corpus.events, 1);
        assert_eq!(first.corpus.total_event_chars, 11);
        let stored = load_corpus_counts_cache(&conn).unwrap();
        assert_eq!(stored.max_event_id, 1);

        // Tamper the cached total: a warm call must reuse it instead of
        // re-scanning SUM(LENGTH(content)) over the events table.
        let tampered = CorpusCountsCacheEntry {
            sessions: 1,
            events: 1,
            max_event_id: 1,
            total_event_chars: 123_456,
        };
        conn.execute(
            "UPDATE analysis_cache SET result_json = ?1 WHERE content_hash = ?2",
            params![
                serde_json::to_string(&tampered).unwrap(),
                CORPUS_COUNTS_CACHE_KEY
            ],
        )
        .unwrap();
        let warm = compute_advisor(&conn, 10, "patch", "authoring", None).unwrap();
        assert_eq!(
            warm.corpus.total_event_chars, 123_456,
            "warm advisor call must reuse the cached total_event_chars"
        );

        // Inserting a new event changes the fingerprint and invalidates the cache.
        conn.execute(
            "INSERT INTO events (session_id, seq, role, event_type, content) VALUES ('s1',2,'user','message','second event content')",
            [],
        )
        .unwrap();
        let recomputed = compute_advisor(&conn, 10, "patch", "authoring", None).unwrap();
        assert_eq!(recomputed.corpus.events, 2);
        assert_eq!(
            recomputed.corpus.total_event_chars,
            11 + "second event content".len() as i64
        );
        assert_ne!(
            recomputed.corpus.total_event_chars, 123_456,
            "cache must be invalidated when a new event is inserted"
        );
        let restored = load_corpus_counts_cache(&conn).unwrap();
        assert_eq!(
            restored.total_event_chars,
            recomputed.corpus.total_event_chars
        );
    }

    #[test]
    fn model_advisor_warm_cache_is_fast_on_synthetic_corpus() {
        let conn = test_conn();
        let content: String = "x".repeat(2_048);
        let tx = conn.unchecked_transaction().unwrap();
        for s in 0..500 {
            let session_id = format!("synthetic-{s:03}");
            tx.execute(
                "INSERT INTO sessions (id, source_name, primary_model, started_at) VALUES (?1,'claude_code','gpt-5',?2)",
                params![session_id, format!("2026-01-{:02}T10:00:00Z", (s % 28) + 1)],
            )
            .unwrap();
        }
        for e in 0..10_000i64 {
            let session_id = format!("synthetic-{:03}", e / 20);
            tx.execute(
                "INSERT INTO events (session_id, seq, role, event_type, content) VALUES (?1,?2,'user','message',?3)",
                params![session_id, e % 20 + 1, content],
            )
            .unwrap();
        }
        tx.commit().unwrap();

        // Fingerprint queries are answered from covering indexes.
        let count_plan = explain_plan(&conn, "SELECT COUNT(*) FROM events");
        assert!(
            count_plan
                .iter()
                .any(|p| p.contains("USING") && p.contains("INDEX")),
            "expected COUNT(*) to use a covering index, got {:?}",
            count_plan
        );
        let max_plan = explain_plan(&conn, "SELECT MAX(id) FROM events");
        assert!(
            !max_plan.iter().any(|p| p.contains("SCAN events")),
            "MAX(id) must be answered from the rowid primary key without a full scan, got {:?}",
            max_plan
        );

        let cold_start = std::time::Instant::now();
        let cold = compute_advisor(&conn, 50, "patch", "authoring", None).unwrap();
        let cold_elapsed = cold_start.elapsed();
        let warm_start = std::time::Instant::now();
        let warm = compute_advisor(&conn, 50, "patch", "authoring", None).unwrap();
        let warm_elapsed = warm_start.elapsed();

        assert_eq!(warm.corpus.sessions, 500);
        assert_eq!(warm.corpus.events, 10_000);
        assert_eq!(
            warm.corpus.total_event_chars, cold.corpus.total_event_chars,
            "warm call must reuse the cached total_event_chars"
        );
        assert_eq!(warm.corpus.total_event_chars, 10_000 * 2_048);
        let warm_ms = warm_elapsed.as_millis();
        let cold_ms = cold_elapsed.as_millis();
        assert!(
            warm_ms < cold_ms || cold_ms == 0,
            "warm cache ({warm_ms} ms) must be at least as fast as the cold scan ({cold_ms} ms)"
        );
        assert!(
            warm_ms < 500,
            "warm advisor call took {warm_ms} ms on 500 sessions / 10,000 events"
        );
        println!("model-advisor synthetic corpus: cold {cold_ms} ms, warm {warm_ms} ms (500 sessions / 10,000 events, ~20 MB content)");
    }
}
