//! Live concurrent multi-model Arena runner.
//!
//! Uses bounded concurrency via `tokio::sync::Semaphore`, persists each
//! completed result immediately, enforces spend limits, and supports
//! cancellation through `CancellationToken`.

use anyhow::{anyhow, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};
#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::inference::{
    BoxFuture, CancellationToken, ChatMessage, CompletionRequest, CompletionResponse,
    FireworksClient, SemanticBackend,
};
use crate::pricing;

use super::apply_ab_migration;
use super::builder::get_full_tasks;
use super::harness::Harness;
use super::schema::{
    now_rfc3339, parse_constraints_json, BenchmarkTaskFull, StartContextAbRequest,
    StartContextAbResponse,
};
use super::verifiers::{verify_task_with_options, VerificationOutcome};

fn active_tokens() -> &'static Mutex<HashMap<i64, CancellationToken>> {
    static TOKENS: OnceLock<Mutex<HashMap<i64, CancellationToken>>> = OnceLock::new();
    TOKENS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn usd_to_micros(usd: f64) -> u64 {
    if !usd.is_finite() || usd <= 0.0 {
        return 0;
    }
    (usd * 1_000_000.0).round() as u64
}

pub(crate) fn micros_to_usd(micros: u64) -> f64 {
    micros as f64 / 1_000_000.0
}

const UNKNOWN_PRICING_SPEND_GUARD: &str =
    "unknown model pricing cannot be bounded by estimated spend limit";

const SKIPPED_UNPRICED_MODEL_ERROR: &str = "skipped: model pricing unknown under spend limit";

fn model_is_explicitly_free(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    m.contains(":free")
        || m.ends_with("-free")
        || m.ends_with("_free")
        || m.starts_with("free-")
        || m == "free"
}

/// Resolve a bounded cost estimate for spend-limit scheduling. Unknown or
/// unpriced models must not silently become `$0`; only a positive estimate or
/// an explicitly free / statically known model with a `$0` estimate is allowed.
fn spend_limit_cost_estimate(
    provider: &dyn ArenaProvider,
    request: &ArenaRequest,
) -> std::result::Result<f64, String> {
    let estimate = provider.estimate_cost_usd(request);
    let static_known = pricing::estimate_cost_usd(&request.model, 1, 1, 0, 0)
        .cost_usd
        .is_some();
    match estimate {
        Some(est) if est.is_finite() && est > 0.0 => Ok(est),
        Some(est) if est == 0.0 && (static_known || model_is_explicitly_free(&request.model)) => {
            Ok(0.0)
        }
        _ => Err(format!(
            "{UNKNOWN_PRICING_SPEND_GUARD}: model '{}' has no known or explicitly free pricing",
            request.model
        )),
    }
}

fn record_skipped_model_error(
    conn: &Connection,
    run_id: i64,
    job: &Job,
    reason: &str,
) -> Result<()> {
    let now = now_rfc3339();
    let verifier_json = json!({
        "passed": false,
        "reason": "provider error",
        "error": reason,
    })
    .to_string();
    conn.execute(
        "INSERT INTO arena_results (
            run_id, task_id, model, attempt, status, response_text,
            verifier_output_json, input_tokens, output_tokens, latency_ms,
            cost_usd, error_message, created_at
         ) VALUES (?1,?2,?3,?4,'error',NULL,?5,0,0,0,0.0,?6,?7)
         ON CONFLICT(run_id, task_id, model, attempt) DO UPDATE SET
            status='error', response_text=NULL,
            verifier_output_json=excluded.verifier_output_json,
            input_tokens=0, output_tokens=0, latency_ms=0, cost_usd=0.0,
            error_message=excluded.error_message, created_at=excluded.created_at",
        params![
            run_id,
            job.task.id,
            job.model,
            job.attempt,
            verifier_json,
            reason,
            now
        ],
    )?;
    Ok(())
}

/// Atomically reserve `estimated` micro-USD against the shared spend ledger
/// with a compare-and-swap loop. Returns false (and does not mutate the
/// ledger) when `current + estimated > limit`, in which case the caller must
/// refuse to fire the provider call.
pub(crate) fn try_reserve_micros(shared: &AtomicU64, estimated: u64, limit: u64) -> bool {
    let mut current = shared.load(Ordering::SeqCst);
    loop {
        let Some(next) = current.checked_add(estimated) else {
            return false;
        };
        if next > limit {
            return false;
        }
        match shared.compare_exchange(current, next, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return true,
            Err(actual) => current = actual,
        }
    }
}

/// Adjust the shared spend ledger by `actual - reserved` after a provider call
/// completes. Applied as a single net step so concurrent readers never see a
/// transient inflated or deflated value.
pub(crate) fn usd_adjust_micros(shared: &AtomicU64, actual: u64, reserved: u64) {
    if actual >= reserved {
        if actual > reserved {
            shared.fetch_add(actual - reserved, Ordering::SeqCst);
        }
    } else {
        shared.fetch_sub(reserved - actual, Ordering::SeqCst);
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartArenaRequest {
    pub benchmark_id: i64,
    pub models: Vec<String>,
    #[serde(default)]
    pub attempts_per_task: Option<i64>,
    #[serde(default)]
    pub concurrency: Option<i64>,
    #[serde(default)]
    pub max_output_tokens: Option<i64>,
    #[serde(default)]
    pub spend_limit_usd: Option<f64>,
    #[serde(default)]
    pub allow_local_exec: bool,
    #[serde(default)]
    pub execution_mode: Option<String>,
    #[serde(default)]
    pub max_turns: Option<u32>,
    /// Opt-in to include `draft` / `failed_validation` tasks. By default only
    /// `validated` tasks are scheduled (fail-to-pass-verified task gate).
    #[serde(default)]
    pub allow_draft_experimental: bool,
}

impl StartArenaRequest {
    pub fn normalized_execution_mode(&self) -> &str {
        match self.execution_mode.as_deref().map(str::trim) {
            Some("agentic") => "agentic",
            _ => "patch",
        }
    }

    pub fn normalized_max_turns(&self) -> u32 {
        self.max_turns.unwrap_or(8).clamp(1, 20)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArenaRun {
    pub id: i64,
    pub benchmark_id: Option<i64>,
    pub status: String,
    pub models: Vec<String>,
    pub attempts_per_task: i64,
    pub concurrency: i64,
    pub max_output_tokens: i64,
    pub spend_limit_usd: Option<f64>,
    pub total_requests: i64,
    pub completed_requests: i64,
    pub estimated_cost_usd: f64,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArenaResultRow {
    pub id: i64,
    pub run_id: i64,
    pub task_id: i64,
    pub model: String,
    pub attempt: i64,
    pub status: String,
    pub response_text: Option<String>,
    pub verifier_output_json: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub latency_ms: i64,
    pub cost_usd: f64,
    pub error_message: Option<String>,
    pub created_at: String,
    /// Model that answered. A router such as `auto` picks one per request.
    pub served_model: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArenaTaskInfo {
    pub id: i64,
    pub title: String,
    pub category: Option<String>,
    pub difficulty: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArenaMatrixCell {
    pub task_id: i64,
    pub task_title: String,
    pub model: String,
    pub attempts: i64,
    pub passed: i64,
    pub failed: i64,
    pub errors: i64,
    pub running: i64,
    pub latest_status: Option<String>,
    pub median_latency_ms: Option<f64>,
    pub cost_usd: f64,
}

/// Version tag for the verifier stack. Bump when verification semantics change
/// so comparisons across different verifier versions are never blended.
/// v2: Python answers are plain text instead of a JSON string.
pub const VERIFIER_VERSION: &str = "v2";

const EXPERIMENT_HASH_PREFIX_LEN: usize = 16;

/// Immutable experimental identity for an arena run. Two runs are directly
/// comparable only when every field except the intended context intervention
/// is identical. New runs persist this identity in `arena_runs.identity_json`
/// and `arena_runs.identity_hash` at creation time.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExperimentIdentity {
    #[serde(default)]
    pub benchmark_id: i64,
    #[serde(default)]
    pub benchmark_revision_hash: String,
    #[serde(default)]
    pub task_set_hash: String,
    #[serde(default)]
    pub execution_mode: String,
    #[serde(default)]
    pub max_output_tokens: i64,
    #[serde(default)]
    pub max_turns: u32,
    #[serde(default)]
    pub attempts_per_task: i64,
    /// `"baseline"` or `"context:<sha256_prefix>"`.
    #[serde(default)]
    pub context_condition: String,
    /// `"baseline"` or the full SHA-256 hex digest of the complete context.
    #[serde(default)]
    pub full_context_hash: String,
    #[serde(default)]
    pub verifier_version: String,
}

impl ExperimentIdentity {
    /// Deterministic SHA-256 hex prefix over the canonical field encoding.
    pub fn identity_hash(&self) -> String {
        let canonical = format!(
            "benchmark_id={};benchmark_revision_hash={};task_set_hash={};execution_mode={};max_output_tokens={};max_turns={};attempts_per_task={};context_condition={};full_context_hash={};verifier_version={}",
            self.benchmark_id,
            self.benchmark_revision_hash,
            self.task_set_hash,
            self.execution_mode,
            self.max_output_tokens,
            self.max_turns,
            self.attempts_per_task,
            self.context_condition,
            self.full_context_hash,
            self.verifier_version
        );
        let hash = crate::tasks::sha256_hex(&canonical);
        hash[..EXPERIMENT_HASH_PREFIX_LEN.min(hash.len())].to_string()
    }
}

/// Compute the full SHA-256 hex digest of a system context. `None` or blank
/// context is `"baseline"`. Never truncates the input context.
pub fn compute_full_context_hash(context: Option<&str>) -> String {
    match context.map(str::trim).filter(|s| !s.is_empty()) {
        Some(ctx) => crate::tasks::sha256_hex(ctx),
        None => "baseline".to_string(),
    }
}

/// Derive the display context condition from a persisted full context hash.
pub fn context_condition_from_full_hash(full_context_hash: &str) -> String {
    let hash = full_context_hash.trim();
    if hash.is_empty() || hash.eq_ignore_ascii_case("baseline") {
        "baseline".to_string()
    } else if hash.starts_with("context:") {
        hash.to_string()
    } else {
        format!(
            "context:{}",
            &hash[..EXPERIMENT_HASH_PREFIX_LEN.min(hash.len())]
        )
    }
}

/// Compute the context condition label for a system context. `None` or blank
/// context is `"baseline"`; otherwise `"context:<sha256_prefix>"`.
pub fn compute_context_condition(system_context: Option<&str>) -> String {
    context_condition_from_full_hash(&compute_full_context_hash(system_context))
}

/// Deterministic hash over the sorted task set: task ids, prompts, verifier
/// types, and verifier configuration JSON.
pub fn compute_task_set_hash(tasks: &[BenchmarkTaskFull]) -> String {
    let mut sorted: Vec<&BenchmarkTaskFull> = tasks.iter().collect();
    sorted.sort_by_key(|task| task.id);
    let entries: Vec<serde_json::Value> = sorted
        .iter()
        .map(|task| {
            json!({
                "id": task.id,
                "prompt": &task.prompt,
                "verification_type": &task.verification_type,
                "verification_config_json": &task.verification_spec_json,
            })
        })
        .collect();
    let canonical = serde_json::to_string(&entries).unwrap_or_default();
    crate::tasks::sha256_hex(&canonical)
}

/// `arena_runs` does not persist `execution_mode`; legacy rows default to
/// `"structured"`.
pub fn run_execution_mode(_run: &ArenaRun) -> String {
    "structured".to_string()
}

fn table_columns(conn: &Connection, table: &str) -> HashSet<String> {
    let mut columns = HashSet::new();
    if let Ok(mut stmt) = conn.prepare(&format!("PRAGMA table_info({table})")) {
        if let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) {
            for name in rows.flatten() {
                columns.insert(name.to_ascii_lowercase());
            }
        }
    }
    columns
}

/// Idempotently add the persisted experimental-identity columns to
/// `arena_runs` and the full context hash column to the Context A/B table.
pub fn ensure_arena_identity_columns(conn: &Connection) -> Result<()> {
    let columns = table_columns(conn, "arena_runs");
    if !columns.is_empty() {
        for (name, decl) in [
            ("execution_mode", "TEXT"),
            ("context_hash", "TEXT"),
            ("benchmark_revision_hash", "TEXT"),
            ("task_set_hash", "TEXT"),
            ("verifier_version", "TEXT"),
            ("max_turns", "INTEGER"),
            ("identity_json", "TEXT"),
            ("identity_hash", "TEXT"),
        ] {
            if !columns.contains(name) {
                conn.execute(
                    &format!("ALTER TABLE arena_runs ADD COLUMN {name} {decl}"),
                    [],
                )?;
            }
        }
    }
    for table in ["arena_ab_runs", "context_ab_runs"] {
        let ab_columns = table_columns(conn, table);
        if !ab_columns.is_empty() && !ab_columns.contains("full_context_hash") {
            conn.execute(
                &format!("ALTER TABLE {table} ADD COLUMN full_context_hash TEXT"),
                [],
            )?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArenaRunDetail {
    pub run: ArenaRun,
    pub progress_percent: f64,
    pub tasks: Vec<ArenaTaskInfo>,
    pub matrix: Vec<ArenaMatrixCell>,
    pub results: Vec<ArenaResultRow>,
    #[serde(default)]
    pub experiment_identity: Option<ExperimentIdentity>,
    #[serde(default)]
    pub experiment_identity_hash: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ArenaRequest {
    #[allow(dead_code)] // carried for provider-side request correlation
    pub task_id: i64,
    pub model: String,
    pub prompt: String,
    pub system_context: Option<String>,
    pub max_output_tokens: u32,
    pub task_key: String,
}

#[derive(Debug, Clone)]
pub struct ArenaResponse {
    pub response_text: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub latency_ms: i64,
    pub cost_usd: Option<f64>,
    pub model: String,
}

pub trait ArenaProvider: Send + Sync {
    #[allow(dead_code)] // provider identification used for diagnostics and future logging
    fn name(&self) -> &'static str;
    #[allow(dead_code)] // mock flag used for offline demos
    fn is_mock(&self) -> bool {
        false
    }
    fn estimate_cost_usd(&self, request: &ArenaRequest) -> Option<f64>;
    fn generate<'a>(
        &'a self,
        request: ArenaRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ArenaResponse>>;
}

pub fn compose_prompt(task: &BenchmarkTaskFull) -> String {
    let mut prompt = task.prompt.clone();
    if task.verification_type == "git_patch_test" {
        prompt.push_str(
            "\n\nReturn ONLY a valid unified diff (git apply compatible) inside a ```diff block or JSON response field.",
        );
    }
    if task.verification_type == "python_exec" {
        prompt.push_str(
            "\n\nReturn ONLY the complete Python source code requested by the task inside a ```python block or JSON response field. Use only the Python standard library.",
        );
    }
    if let Some(starter) = &task.starter_code {
        if !starter.trim().is_empty() {
            if task.verification_type == "git_patch_test" {
                prompt.push_str("\n\nTarget file context at base commit:\n```\n");
            } else {
                prompt.push_str("\n\nStarter code:\n```\n");
            }
            prompt.push_str(starter);
            prompt.push_str("\n```");
        }
    }
    let constraints = parse_constraints_json(&task.constraints_json);
    if !constraints.is_empty() {
        prompt.push_str("\n\nConstraints:\n");
        for c in constraints {
            prompt.push_str("- ");
            prompt.push_str(&c);
            prompt.push('\n');
        }
    }
    prompt
}

fn estimate_tokens(chars: usize) -> i64 {
    chars.div_ceil(4) as i64
}

/// Real provider using Fireworks structured output via existing inference.rs.
/// The model is asked to return JSON `{"response":"..."}` so schema enforcement,
/// retries, cancellation, and usage accounting are reused.
pub struct FireworksArenaProvider {
    pub client: FireworksClient,
}

impl FireworksArenaProvider {
    /// Long answers take minutes, so be more patient than other features.
    pub fn new(client: FireworksClient) -> Self {
        let mut config = client.config.clone();
        config.timeout_secs = 600;
        // Ride out a rate limit: about two minutes in total.
        config.max_retries = 8;
        config.retry_base_delay_ms = 1000;
        Self {
            client: client.with_config(config),
        }
    }
}

fn arena_response_schema() -> serde_json::Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["response"],
        "properties": {
            "response": {"type": "string"}
        }
    })
}

fn is_agentic_tool_context(system_context: Option<&str>) -> bool {
    system_context
        .map(|ctx| ctx.contains("\"action\":\"list_files\""))
        .unwrap_or(false)
}

fn prompt_requests_python_code(prompt: &str) -> bool {
    // `compose_prompt` only appends this instruction for `python_exec` tasks.
    // Checking it avoids misclassifying JSON tasks that merely include a
    // Python starter snippet or code fence.
    prompt.contains("Return ONLY the complete Python source code")
}

fn extract_json_arena_response(
    value: serde_json::Value,
    raw_json: &str,
    agentic: bool,
) -> Result<String> {
    if let Some(text) = value.get("response").and_then(|v| v.as_str()) {
        return Ok(text.to_string());
    }
    if let Some(obj) = value.get("response").filter(|v| v.is_object()) {
        return Ok(obj.to_string());
    }
    if agentic && value.get("action").and_then(|v| v.as_str()).is_some() {
        return Ok(raw_json.trim().to_string());
    }
    Err(anyhow!(
        "arena model response missing string 'response' field"
    ))
}

fn extract_arena_response_text(raw: &str, agentic: bool) -> Result<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("arena model response is empty"));
    }
    if trimmed.starts_with("```") {
        let rest = trimmed
            .trim_start_matches('`')
            .trim_start_matches(|c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_')
            .trim_start_matches(['\r', '\n']);
        let inner = rest.rfind("```").map(|end| &rest[..end]).unwrap_or(rest);
        let inner = inner.trim();
        if inner.is_empty() {
            return Err(anyhow!("arena model response fence is empty"));
        }
        if inner.starts_with('{') || inner.starts_with('[') {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(inner) {
                return extract_json_arena_response(value, inner, agentic);
            }
        }
        return Ok(inner.to_string());
    }
    match serde_json::from_str::<serde_json::Value>(trimmed) {
        Ok(value) => extract_json_arena_response(value, trimmed, agentic),
        Err(_) => {
            if trimmed.starts_with('{') || trimmed.starts_with('[') {
                return Err(anyhow!("arena model response is not valid JSON"));
            }
            Ok(trimmed.to_string())
        }
    }
}

fn arena_base_instruction(agentic: bool, python_code_requested: bool) -> &'static str {
    if agentic {
        "Return only JSON matching the schema: {\"response\": \"<one JSON tool action object>\"}. Put exactly one tool action object as a string in the response field, for example {\"response\":\"{\\\"action\\\":\\\"list_files\\\",\\\"path\\\":\\\".\\\"}\"}. Do not wrap the JSON in markdown fences."
    } else if python_code_requested {
        "Answer the benchmark task. The prompt asks for Python code: return only JSON matching the schema: {\"response\": \"<complete Python source code only>\"}. Put the full Python source code in the response string, using only the Python standard library, with no markdown fences and no extra prose."
    } else {
        "Answer the benchmark task. Return only JSON matching the schema: {\"response\": \"<final answer or code only>\"}. Do not wrap the JSON in markdown fences."
    }
}

impl ArenaProvider for FireworksArenaProvider {
    fn name(&self) -> &'static str {
        "fireworks"
    }

    fn estimate_cost_usd(&self, request: &ArenaRequest) -> Option<f64> {
        let context_chars = request
            .system_context
            .as_deref()
            .map(|s| s.chars().count())
            .unwrap_or(0);
        let prompt_tokens = estimate_tokens(request.prompt.chars().count() + context_chars + 300);
        let output_tokens = request.max_output_tokens as i64;
        // The spend limit relies on this, so prefer the published price.
        let listed = crate::rates::table().cost(&crate::rates::Usage {
            model: &format!("fireworks_ai/{}", request.model),
            input: prompt_tokens,
            output: output_tokens,
            ..Default::default()
        });
        if listed.is_some() {
            return listed;
        }
        let price = pricing::estimate_cost_usd(&request.model, prompt_tokens, output_tokens, 0, 0);
        if price.cost_usd.is_some() {
            return price.cost_usd;
        }
        self.client
            .config
            .estimate_cost_usd(prompt_tokens as u64, output_tokens as u64)
    }

    fn generate<'a>(
        &'a self,
        request: ArenaRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ArenaResponse>> {
        Box::pin(async move {
            let started = Instant::now();
            let schema = arena_response_schema();
            let agentic = is_agentic_tool_context(request.system_context.as_deref());
            let python_code_requested = prompt_requests_python_code(&request.prompt);
            let base_instruction = if python_code_requested && !agentic {
                "Solve the task. Reply with the complete Python source code in one ```python block."
            } else {
                arena_base_instruction(agentic, python_code_requested)
            };
            let system_content = match request
                .system_context
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(ctx) => format!("{ctx}\n\n{base_instruction}"),
                None => base_instruction.to_string(),
            };
            let completion = CompletionRequest {
                model: request.model.clone(),
                messages: vec![
                    ChatMessage {
                        role: "system".to_string(),
                        content: system_content,
                    },
                    ChatMessage {
                        role: "user".to_string(),
                        content: request.prompt.clone(),
                    },
                ],
                schema_name: "arena_response".to_string(),
                schema,
                max_tokens: request.max_output_tokens,
                temperature: 0.0,
                task_key: request.task_key.clone(),
                allowed_event_ids: Vec::new(),
            };
            // Code inside a JSON string is an extra difficulty that says nothing
            // about the task, so ask for code as plain text.
            let plain = python_code_requested && !agentic;
            let response: CompletionResponse = if plain {
                self.client.complete_stream(&completion, cancel).await?
            } else {
                self.client.complete(completion, cancel).await?
            };
            let text = if plain {
                response.content.clone()
            } else {
                extract_arena_response_text(&response.content, agentic)?
            };
            let input_tokens = response.usage.prompt_tokens as i64;
            let output_tokens = response.usage.completion_tokens as i64;
            let cost = response
                .cost_usd
                .or_else(|| {
                    pricing::estimate_cost_usd(&response.model, input_tokens, output_tokens, 0, 0)
                        .cost_usd
                })
                .or_else(|| {
                    self.client.config.estimate_cost_usd(
                        response.usage.prompt_tokens,
                        response.usage.completion_tokens,
                    )
                });
            Ok(ArenaResponse {
                response_text: text,
                input_tokens,
                output_tokens,
                latency_ms: if response.latency_ms > 0 {
                    response.latency_ms as i64
                } else {
                    started.elapsed().as_millis() as i64
                },
                cost_usd: cost,
                model: if response.model.trim().is_empty() {
                    request.model
                } else {
                    response.model
                },
            })
        })
    }
}

/// OpenRouter chat-completions provider supporting provider-prefixed model
/// slugs (for example `anthropic/claude-sonnet-5.5`, `openai/gpt-5.6-luna`).
pub struct OpenRouterArenaProvider {
    pub api_key: String,
    pub base_url: String,
    http: reqwest::Client,
}

impl OpenRouterArenaProvider {
    pub fn new(api_key: String, base_url: String) -> Self {
        let http = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(600))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            api_key,
            base_url,
            http,
        }
    }
}

impl ArenaProvider for OpenRouterArenaProvider {
    fn name(&self) -> &'static str {
        "openrouter"
    }

    fn estimate_cost_usd(&self, request: &ArenaRequest) -> Option<f64> {
        let context_chars = request
            .system_context
            .as_deref()
            .map(|s| s.chars().count())
            .unwrap_or(0);
        let prompt_tokens = estimate_tokens(request.prompt.chars().count() + context_chars + 300);
        let output_tokens = request.max_output_tokens as i64;
        pricing::estimate_cost_usd(&request.model, prompt_tokens, output_tokens, 0, 0).cost_usd
    }

    fn generate<'a>(
        &'a self,
        request: ArenaRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ArenaResponse>> {
        Box::pin(async move {
            let started = Instant::now();
            let agentic = is_agentic_tool_context(request.system_context.as_deref());
            let python_code_requested = prompt_requests_python_code(&request.prompt);
            let base_instruction = arena_base_instruction(agentic, python_code_requested);
            let system_content = match request
                .system_context
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(ctx) => format!("{ctx}\n\n{base_instruction}"),
                None => base_instruction.to_string(),
            };
            let messages = vec![
                ChatMessage {
                    role: "system".to_string(),
                    content: system_content,
                },
                ChatMessage {
                    role: "user".to_string(),
                    content: request.prompt.clone(),
                },
            ];
            let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
            let body = json!({
                "model": request.model.clone(),
                "messages": messages,
                "max_tokens": request.max_output_tokens,
                "temperature": 0.0,
            });
            let max_retries = 2usize;
            let mut attempt = 0usize;
            let payload = loop {
                if cancel.is_cancelled() {
                    return Err(anyhow!("inference cancelled"));
                }
                let send = self
                    .http
                    .post(&url)
                    .header("Authorization", format!("Bearer {}", self.api_key))
                    .header("HTTP-Referer", "http://127.0.0.1:8472")
                    .header("X-Title", "Palinex")
                    .json(&body)
                    .send();
                let outcome = tokio::select! {
                    _ = cancel.cancelled() => return Err(anyhow!("inference cancelled")),
                    r = send => r,
                };
                match outcome {
                    Ok(resp) => {
                        let status = resp.status();
                        if status.is_success() {
                            let parsed = tokio::select! {
                                _ = cancel.cancelled() => return Err(anyhow!("inference cancelled")),
                                r = resp.json::<serde_json::Value>() => r,
                            };
                            match parsed {
                                Ok(value) => break value,
                                Err(_) => {
                                    return Err(anyhow!(
                                        "OpenRouter returned invalid JSON envelope"
                                    ))
                                }
                            }
                        }
                        let retryable = status.as_u16() == 429 || status.is_server_error();
                        let text = resp.text().await.unwrap_or_default();
                        let snippet: String = text.chars().take(300).collect();
                        let msg = format!(
                            "OpenRouter returned HTTP {}: {}",
                            status.as_u16(),
                            snippet.trim()
                        );
                        if !retryable || attempt >= max_retries {
                            return Err(anyhow!(msg));
                        }
                    }
                    Err(e) => {
                        let msg = format!("OpenRouter request failed: {e}");
                        if attempt >= max_retries {
                            return Err(anyhow!(msg));
                        }
                    }
                }
                attempt += 1;
                let delay_ms = 500u64.saturating_mul(1u64 << attempt.min(4));
                tokio::select! {
                    _ = cancel.cancelled() => return Err(anyhow!("inference cancelled")),
                    _ = tokio::time::sleep(std::time::Duration::from_millis(delay_ms.min(10_000))) => {}
                }
            };
            let finish_reason = payload
                .pointer("/choices/0/finish_reason")
                .and_then(|v| v.as_str());
            if finish_reason == Some("length") {
                return Err(crate::inference::TruncatedAnswer::new(
                    &payload,
                    &request.model,
                    started,
                )
                .into());
            }
            let content = payload
                .pointer("/choices/0/message/content")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let text = extract_arena_response_text(&content, agentic)?;
            let usage = payload.get("usage");
            let mut prompt_tokens = usage
                .and_then(|u| u.get("prompt_tokens"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            let mut completion_tokens = usage
                .and_then(|u| u.get("completion_tokens"))
                .and_then(|v| v.as_i64())
                .unwrap_or(0);
            if prompt_tokens == 0 && completion_tokens == 0 {
                let prompt_chars = request.prompt.chars().count()
                    + request
                        .system_context
                        .as_deref()
                        .map(|s| s.chars().count())
                        .unwrap_or(0);
                prompt_tokens = estimate_tokens(prompt_chars);
                completion_tokens = estimate_tokens(content.chars().count());
            }
            let returned_model = payload
                .get("model")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| request.model.clone());
            let usage_cost = usage
                .and_then(|u| u.get("cost"))
                .and_then(|v| v.as_f64())
                .filter(|c| c.is_finite() && *c >= 0.0);
            let cost = usage_cost.or_else(|| {
                pricing::estimate_cost_usd(&returned_model, prompt_tokens, completion_tokens, 0, 0)
                    .cost_usd
            });
            Ok(ArenaResponse {
                response_text: text,
                input_tokens: prompt_tokens,
                output_tokens: completion_tokens,
                latency_ms: started.elapsed().as_millis() as i64,
                cost_usd: cost,
                model: returned_model,
            })
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ArenaProviderRoute {
    Fireworks,
    OpenRouter,
    /// A coding agent on this computer.
    Harness,
}

/// Routes Fireworks model IDs to Fireworks and provider-prefixed model slugs
/// (for example `anthropic/...`, `openai/...`, `google/...`) to OpenRouter.
pub struct HybridArenaProvider {
    pub fireworks: Option<FireworksArenaProvider>,
    pub openrouter: Option<OpenRouterArenaProvider>,
}

impl HybridArenaProvider {
    pub fn new(
        fireworks: Option<FireworksArenaProvider>,
        openrouter: Option<OpenRouterArenaProvider>,
    ) -> Self {
        Self {
            fireworks,
            openrouter,
        }
    }

    pub fn route_model(&self, model: &str) -> std::result::Result<ArenaProviderRoute, String> {
        let trimmed = model.trim();
        if let Some((harness, _)) = Harness::parse(trimmed) {
            return match harness.find() {
                Some(_) => Ok(ArenaProviderRoute::Harness),
                None => Err(format!("the coding agent of '{trimmed}' is not installed")),
            };
        }
        let lower = trimmed.to_ascii_lowercase();
        if lower.starts_with("accounts/fireworks/") {
            return if self.fireworks.is_some() {
                Ok(ArenaProviderRoute::Fireworks)
            } else {
                Err(format!(
                    "model '{trimmed}' requires Fireworks (add a key in Settings)"
                ))
            };
        }
        const OPENROUTER_PREFIXES: &[&str] = &[
            "anthropic/",
            "openai/",
            "google/",
            "deepseek/",
            "qwen/",
            "moonshotai/",
            "z-ai/",
            "meta-llama/",
            "mistralai/",
            "x-ai/",
        ];
        let provider_prefixed = OPENROUTER_PREFIXES
            .iter()
            .any(|prefix| lower.starts_with(prefix));
        if provider_prefixed || lower.contains('/') {
            return if self.openrouter.is_some() {
                Ok(ArenaProviderRoute::OpenRouter)
            } else {
                Err(format!(
                    "model '{trimmed}' requires OpenRouter (add a key in Settings)"
                ))
            };
        }
        if self.fireworks.is_some() {
            Ok(ArenaProviderRoute::Fireworks)
        } else {
            Err(format!(
                "model '{trimmed}' requires Fireworks (add a key in Settings); \
                 alternatively use a provider-prefixed OpenRouter slug such as \
                 'anthropic/claude-sonnet-5.5' with OPENROUTER_API_KEY configured"
            ))
        }
    }

    pub fn ensure_routable(&self, model: &str) -> std::result::Result<(), String> {
        self.route_model(model).map(|_| ())
    }
}

impl ArenaProvider for HybridArenaProvider {
    fn name(&self) -> &'static str {
        "hybrid"
    }

    fn estimate_cost_usd(&self, request: &ArenaRequest) -> Option<f64> {
        match self.route_model(&request.model) {
            Ok(ArenaProviderRoute::Fireworks) => self
                .fireworks
                .as_ref()
                .and_then(|provider| provider.estimate_cost_usd(request)),
            Ok(ArenaProviderRoute::OpenRouter) => self
                .openrouter
                .as_ref()
                .and_then(|provider| provider.estimate_cost_usd(request)),
            Ok(ArenaProviderRoute::Harness) => super::harness::estimate_cost_usd(&request.model),
            Err(_) => None,
        }
    }

    fn generate<'a>(
        &'a self,
        request: ArenaRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ArenaResponse>> {
        Box::pin(async move {
            match self.route_model(&request.model) {
                Ok(ArenaProviderRoute::Fireworks) => {
                    let provider = self
                        .fireworks
                        .as_ref()
                        .ok_or_else(|| anyhow!("Fireworks is not configured"))?;
                    provider.generate(request, cancel).await
                }
                Ok(ArenaProviderRoute::OpenRouter) => {
                    let provider = self
                        .openrouter
                        .as_ref()
                        .ok_or_else(|| anyhow!("OpenRouter is not configured"))?;
                    provider.generate(request, cancel).await
                }
                Ok(ArenaProviderRoute::Harness) => {
                    Err(anyhow!("a coding agent needs the whole task"))
                }
                Err(message) => Err(anyhow!(message)),
            }
        })
    }
}

/// Deterministic mock provider for tests and offline demos.
#[cfg(test)]
pub struct MockArenaProvider {
    answers: HashMap<String, HashMap<String, String>>,
    default_answers: HashMap<String, String>,
    context_answers: HashMap<String, HashMap<String, String>>,
    context_default_answers: HashMap<String, String>,
    fail_models: HashSet<String>,
    delay_ms: u64,
    context_delay_ms: Option<u64>,
    cost_per_request_usd: f64,
    context_cost_per_request_usd: Option<f64>,
    input_tokens: i64,
    output_tokens: i64,
    calls: AtomicUsize,
    requests: Mutex<Vec<ArenaRequest>>,
}

#[cfg(test)]
impl Default for MockArenaProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[allow(dead_code)] // mock builder helpers; individual tests use different subsets
impl MockArenaProvider {
    pub fn new() -> Self {
        Self {
            answers: HashMap::new(),
            default_answers: HashMap::new(),
            context_answers: HashMap::new(),
            context_default_answers: HashMap::new(),
            fail_models: HashSet::new(),
            delay_ms: 0,
            context_delay_ms: None,
            cost_per_request_usd: 0.0,
            context_cost_per_request_usd: None,
            input_tokens: 10,
            output_tokens: 10,
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        }
    }
    pub fn with_answer(mut self, model: &str, prompt: &str, answer: &str) -> Self {
        self.answers
            .entry(model.to_string())
            .or_default()
            .insert(prompt.to_string(), answer.to_string());
        self
    }
    pub fn with_model_default(mut self, model: &str, answer: &str) -> Self {
        self.default_answers
            .insert(model.to_string(), answer.to_string());
        self
    }
    pub fn with_context_answer(mut self, model: &str, prompt: &str, answer: &str) -> Self {
        self.context_answers
            .entry(model.to_string())
            .or_default()
            .insert(prompt.to_string(), answer.to_string());
        self
    }
    pub fn with_context_model_default(mut self, model: &str, answer: &str) -> Self {
        self.context_default_answers
            .insert(model.to_string(), answer.to_string());
        self
    }
    pub fn with_fail_model(mut self, model: &str) -> Self {
        self.fail_models.insert(model.to_string());
        self
    }
    pub fn with_delay(mut self, delay_ms: u64) -> Self {
        self.delay_ms = delay_ms;
        self
    }
    pub fn with_context_delay(mut self, delay_ms: u64) -> Self {
        self.context_delay_ms = Some(delay_ms);
        self
    }
    pub fn with_cost_per_request(mut self, cost_usd: f64) -> Self {
        self.cost_per_request_usd = cost_usd;
        self
    }
    pub fn with_context_cost_per_request(mut self, cost_usd: f64) -> Self {
        self.context_cost_per_request_usd = Some(cost_usd);
        self
    }
    pub fn with_tokens(mut self, input_tokens: i64, output_tokens: i64) -> Self {
        self.input_tokens = input_tokens;
        self.output_tokens = output_tokens;
        self
    }
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    pub fn request_count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
    pub fn recorded_requests(&self) -> Vec<ArenaRequest> {
        self.requests.lock().unwrap().clone()
    }
}

#[cfg(test)]
impl ArenaProvider for MockArenaProvider {
    fn name(&self) -> &'static str {
        "mock"
    }
    fn is_mock(&self) -> bool {
        true
    }
    fn estimate_cost_usd(&self, request: &ArenaRequest) -> Option<f64> {
        let has_context = request
            .system_context
            .as_deref()
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        if has_context {
            Some(
                self.context_cost_per_request_usd
                    .unwrap_or(self.cost_per_request_usd),
            )
        } else {
            Some(self.cost_per_request_usd)
        }
    }
    fn generate<'a>(
        &'a self,
        request: ArenaRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ArenaResponse>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.requests.lock().unwrap().push(request.clone());
            let has_context = request
                .system_context
                .as_deref()
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false);
            let delay_ms = if has_context {
                self.context_delay_ms.unwrap_or(self.delay_ms)
            } else {
                self.delay_ms
            };
            let cost_usd = if has_context {
                self.context_cost_per_request_usd
                    .unwrap_or(self.cost_per_request_usd)
            } else {
                self.cost_per_request_usd
            };
            if delay_ms > 0 {
                tokio::select! {
                    _ = cancel.cancelled() => return Err(anyhow!("inference cancelled")),
                    _ = tokio::time::sleep(std::time::Duration::from_millis(delay_ms)) => {}
                }
            }
            if cancel.is_cancelled() {
                return Err(anyhow!("inference cancelled"));
            }
            if self.fail_models.contains(&request.model) {
                return Err(anyhow!("mock provider failure for model {}", request.model));
            }
            let context_override = if has_context {
                self.context_answers
                    .get(&request.model)
                    .and_then(|m| m.get(&request.prompt))
                    .or_else(|| self.context_default_answers.get(&request.model))
            } else {
                None
            };
            let response_text = context_override
                .or_else(|| {
                    self.answers
                        .get(&request.model)
                        .and_then(|m| m.get(&request.prompt))
                })
                .or_else(|| self.default_answers.get(&request.model))
                .cloned()
                .unwrap_or_else(|| {
                    format!(
                        "mock-answer from {}: {}",
                        request.model,
                        request.prompt.chars().take(40).collect::<String>()
                    )
                });
            Ok(ArenaResponse {
                response_text,
                input_tokens: self.input_tokens,
                output_tokens: self.output_tokens,
                latency_ms: delay_ms as i64,
                cost_usd: Some(cost_usd),
                model: request.model,
            })
        })
    }
}

fn parse_models_json(raw: &str) -> Vec<String> {
    serde_json::from_str(raw).unwrap_or_default()
}

fn row_to_run(row: &rusqlite::Row<'_>) -> rusqlite::Result<ArenaRun> {
    let models_raw: String = row.get(3)?;
    Ok(ArenaRun {
        id: row.get(0)?,
        benchmark_id: row.get(1)?,
        status: row.get(2)?,
        models: parse_models_json(&models_raw),
        attempts_per_task: row.get(4)?,
        concurrency: row.get(5)?,
        max_output_tokens: row.get(6)?,
        spend_limit_usd: row.get(7)?,
        total_requests: row.get(8)?,
        completed_requests: row.get(9)?,
        estimated_cost_usd: row.get(10)?,
        started_at: row.get(11)?,
        finished_at: row.get(12)?,
        created_at: row.get(13)?,
    })
}

const RUN_SELECT: &str =
    "SELECT id, benchmark_id, status, models_json, attempts_per_task, concurrency,
    max_output_tokens, spend_limit_usd, total_requests, completed_requests, estimated_cost_usd,
    started_at, finished_at, created_at FROM arena_runs";

pub fn get_run(conn: &Connection, run_id: i64) -> Result<Option<ArenaRun>> {
    Ok(conn
        .query_row(
            &format!("{RUN_SELECT} WHERE id = ?1"),
            params![run_id],
            row_to_run,
        )
        .optional()?)
}

pub fn list_runs(conn: &Connection) -> Result<Vec<ArenaRun>> {
    let mut stmt = conn.prepare(&format!("{RUN_SELECT} ORDER BY created_at DESC, id DESC"))?;
    let rows = stmt.query_map([], row_to_run)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn count_non_validated_tasks(conn: &Connection, benchmark_id: i64) -> Result<i64> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM benchmark_tasks
         WHERE benchmark_id = ?1
           AND (validation_status IS NULL OR LOWER(TRIM(validation_status)) != 'validated')",
        params![benchmark_id],
        |r| r.get(0),
    )?;
    Ok(count)
}

fn compute_benchmark_revision_hash(conn: &Connection, benchmark_id: i64) -> Result<String> {
    type BenchmarkRevisionRow = (
        String,
        Option<String>,
        String,
        String,
        Option<String>,
        String,
    );
    let row: Option<BenchmarkRevisionRow> = conn
        .query_row(
            "SELECT name, description, version, origin, language, updated_at
             FROM benchmarks WHERE id = ?1",
            params![benchmark_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    let canonical = match row {
        Some((name, description, version, origin, language, updated_at)) => {
            serde_json::to_string(&json!([
                benchmark_id,
                name,
                description,
                version,
                origin,
                language,
                updated_at
            ]))?
        }
        None => format!("benchmark:{benchmark_id}"),
    };
    Ok(crate::tasks::sha256_hex(&canonical))
}

fn resolve_execution_mode(req: &StartArenaRequest, tasks: &[BenchmarkTaskFull]) -> String {
    if let Some(explicit) = req
        .execution_mode
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return match explicit.to_ascii_lowercase().as_str() {
            "agentic" => "agentic".to_string(),
            "python_exec" => "python_exec".to_string(),
            "patch" | "structured" => "structured".to_string(),
            other => other.to_string(),
        };
    }
    if !tasks.is_empty()
        && tasks
            .iter()
            .all(|task| task.verification_type == "python_exec")
    {
        "python_exec".to_string()
    } else {
        "structured".to_string()
    }
}

pub fn create_run(conn: &Connection, req: &StartArenaRequest) -> Result<i64> {
    create_run_with_context(conn, req, None)
}

pub fn create_run_with_context(
    conn: &Connection,
    req: &StartArenaRequest,
    system_context: Option<&str>,
) -> Result<i64> {
    ensure_arena_identity_columns(conn)?;
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM benchmarks WHERE id = ?1",
            params![req.benchmark_id],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(anyhow!("benchmark not found: {}", req.benchmark_id));
    }
    let all_tasks = get_full_tasks(conn, req.benchmark_id)?;
    if all_tasks.is_empty() {
        return Err(anyhow!("benchmark has no tasks"));
    }
    // Validated-only task gate: schedule `validated` tasks by default so runs
    // never measure unverified (draft / failed_validation) task definitions.
    let tasks: Vec<BenchmarkTaskFull> = if req.allow_draft_experimental {
        all_tasks
    } else {
        all_tasks
            .into_iter()
            .filter(|task| task.validation_status.eq_ignore_ascii_case("validated"))
            .collect()
    };
    if tasks.is_empty() {
        let draft_count = count_non_validated_tasks(conn, req.benchmark_id)?;
        return Err(anyhow!(
            "benchmark {} has no validated tasks: {} task(s) are draft or failed_validation; \
             run task validation first or set allow_draft_experimental=true",
            req.benchmark_id,
            draft_count
        ));
    }
    let mut models: Vec<String> = Vec::new();
    for m in &req.models {
        let trimmed = m.trim();
        if !trimmed.is_empty() && !models.iter().any(|x| x == trimmed) {
            models.push(trimmed.to_string());
        }
    }
    if models.is_empty() {
        return Err(anyhow!("at least one model is required"));
    }
    let attempts = req.attempts_per_task.unwrap_or(1).clamp(1, 10);
    let concurrency = req.concurrency.unwrap_or(2).clamp(1, 32);
    let max_output_tokens = req
        .max_output_tokens
        .unwrap_or(2048)
        .clamp(32, MAX_OUTPUT_TOKENS);
    let spend_limit = req.spend_limit_usd;
    if let Some(limit) = spend_limit {
        if !limit.is_finite() || limit < 0.0 {
            return Err(anyhow!("spend_limit_usd must be a non-negative number"));
        }
    }
    let execution_mode = resolve_execution_mode(req, &tasks);
    let max_turns = req.normalized_max_turns();
    let benchmark_revision_hash = compute_benchmark_revision_hash(conn, req.benchmark_id)?;
    let task_set_hash = compute_task_set_hash(&tasks);
    let full_context_hash = compute_full_context_hash(system_context);
    let context_condition = context_condition_from_full_hash(&full_context_hash);
    let identity = ExperimentIdentity {
        benchmark_id: req.benchmark_id,
        benchmark_revision_hash: benchmark_revision_hash.clone(),
        task_set_hash: task_set_hash.clone(),
        execution_mode: execution_mode.clone(),
        max_output_tokens,
        max_turns,
        attempts_per_task: attempts,
        context_condition,
        full_context_hash: full_context_hash.clone(),
        verifier_version: VERIFIER_VERSION.to_string(),
    };
    let identity_json = serde_json::to_string(&identity)?;
    let identity_hash = identity.identity_hash();
    let total_requests = (tasks.len() as i64) * (models.len() as i64) * attempts;
    let now = now_rfc3339();
    conn.execute(
        "INSERT INTO arena_runs (
            benchmark_id, status, models_json, attempts_per_task, concurrency,
            max_output_tokens, spend_limit_usd, total_requests, completed_requests,
            estimated_cost_usd, started_at, finished_at, created_at,
            execution_mode, context_hash, benchmark_revision_hash, task_set_hash,
            verifier_version, max_turns, identity_json, identity_hash
         ) VALUES (
            ?1, 'queued', ?2, ?3, ?4, ?5, ?6, ?7, 0, 0.0, NULL, NULL, ?8,
            ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16
         )",
        params![
            req.benchmark_id,
            serde_json::to_string(&models)?,
            attempts,
            concurrency,
            max_output_tokens,
            spend_limit,
            total_requests,
            now,
            execution_mode,
            full_context_hash,
            benchmark_revision_hash,
            task_set_hash,
            VERIFIER_VERSION,
            max_turns,
            identity_json,
            identity_hash
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

fn row_to_result(row: &rusqlite::Row<'_>) -> rusqlite::Result<ArenaResultRow> {
    Ok(ArenaResultRow {
        id: row.get(0)?,
        run_id: row.get(1)?,
        task_id: row.get(2)?,
        model: row.get(3)?,
        attempt: row.get(4)?,
        status: row.get(5)?,
        response_text: row.get(6)?,
        verifier_output_json: row.get(7)?,
        input_tokens: row.get(8)?,
        output_tokens: row.get(9)?,
        latency_ms: row.get(10)?,
        cost_usd: row.get(11)?,
        error_message: row.get(12)?,
        created_at: row.get(13)?,
        served_model: row.get(14)?,
    })
}

pub fn get_run_detail(conn: &Connection, run_id: i64) -> Result<Option<ArenaRunDetail>> {
    let Some(run) = get_run(conn, run_id)? else {
        return Ok(None);
    };
    let mut result_stmt = conn.prepare(
        "SELECT id, run_id, task_id, model, attempt, status, response_text, verifier_output_json,
                input_tokens, output_tokens, latency_ms, cost_usd, error_message, created_at,
                served_model
         FROM arena_results WHERE run_id = ?1 ORDER BY id ASC",
    )?;
    let results = result_stmt
        .query_map(params![run_id], row_to_result)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut tasks = Vec::new();
    if let Some(benchmark_id) = run.benchmark_id {
        let mut task_stmt = conn.prepare(
            "SELECT id, title, category, difficulty FROM benchmark_tasks WHERE benchmark_id = ?1 ORDER BY id ASC",
        )?;
        let rows = task_stmt.query_map(params![benchmark_id], |r| {
            Ok(ArenaTaskInfo {
                id: r.get(0)?,
                title: r.get(1)?,
                category: r.get(2)?,
                difficulty: r.get(3)?,
            })
        })?;
        tasks = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    }
    let mut matrix = Vec::new();
    for task in &tasks {
        for model in &run.models {
            let relevant: Vec<&ArenaResultRow> = results
                .iter()
                .filter(|r| r.task_id == task.id && r.model == *model)
                .collect();
            let mut latencies: Vec<f64> = relevant
                .iter()
                .filter(|r| r.latency_ms > 0)
                .map(|r| r.latency_ms as f64)
                .collect();
            latencies.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let median_latency = if latencies.is_empty() {
                None
            } else if latencies.len().is_multiple_of(2) {
                Some((latencies[latencies.len() / 2 - 1] + latencies[latencies.len() / 2]) / 2.0)
            } else {
                Some(latencies[latencies.len() / 2])
            };
            let latest_status = relevant.last().map(|r| r.status.clone());
            matrix.push(ArenaMatrixCell {
                task_id: task.id,
                task_title: task.title.clone(),
                model: model.clone(),
                attempts: relevant.len() as i64,
                passed: relevant.iter().filter(|r| r.status == "passed").count() as i64,
                failed: relevant.iter().filter(|r| r.status == "failed").count() as i64,
                errors: relevant.iter().filter(|r| r.status == "error").count() as i64,
                running: relevant.iter().filter(|r| r.status == "running").count() as i64,
                latest_status,
                median_latency_ms: median_latency,
                cost_usd: relevant.iter().map(|r| r.cost_usd).sum(),
            });
        }
    }
    let progress = if run.total_requests > 0 {
        ((run.completed_requests as f64 / run.total_requests as f64) * 100.0).clamp(0.0, 100.0)
    } else {
        100.0
    };
    let experiment_identity = experiment_identity_for_run(conn, &run);
    let experiment_identity_hash = experiment_identity.as_ref().map(|i| i.identity_hash());
    Ok(Some(ArenaRunDetail {
        run,
        progress_percent: progress,
        tasks,
        matrix,
        results,
        experiment_identity,
        experiment_identity_hash,
    }))
}

/// Return the immutable experimental identity of a run, preferring the
/// identity persisted at run creation and falling back to deterministic
/// derivation for legacy runs.
fn experiment_identity_for_run(conn: &Connection, run: &ArenaRun) -> Option<ExperimentIdentity> {
    let benchmark_id = run.benchmark_id?;
    let columns = table_columns(conn, "arena_runs");
    if columns.contains("identity_json") {
        let raw: Option<String> = conn
            .query_row(
                "SELECT identity_json FROM arena_runs WHERE id = ?1",
                params![run.id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()
            .ok()
            .flatten()
            .flatten();
        if let Some(raw) = raw {
            if let Ok(identity) = serde_json::from_str::<ExperimentIdentity>(&raw) {
                return Some(identity);
            }
        }
    }
    let context_condition =
        ab_optimized_context_condition(conn, run.id).unwrap_or_else(|| "baseline".to_string());
    let full_context_hash = ab_optimized_context_full_hash(conn, run.id)
        .unwrap_or_else(|| context_condition.trim_start_matches("context:").to_string());
    Some(ExperimentIdentity {
        benchmark_id,
        benchmark_revision_hash: String::new(),
        task_set_hash: String::new(),
        execution_mode: run_execution_mode(run),
        max_output_tokens: run.max_output_tokens,
        max_turns: 0,
        attempts_per_task: run.attempts_per_task,
        context_condition,
        full_context_hash,
        verifier_version: VERIFIER_VERSION.to_string(),
    })
}

fn ab_optimized_context_values(
    conn: &Connection,
    run_id: i64,
) -> Option<(Option<String>, Option<String>)> {
    let columns = table_columns(conn, "arena_ab_runs");
    if columns.is_empty() {
        return None;
    }
    let sql = if columns.contains("full_context_hash") {
        "SELECT context_preview, full_context_hash FROM arena_ab_runs
         WHERE optimized_run_id = ?1 ORDER BY id DESC LIMIT 1"
    } else {
        "SELECT context_preview, NULL FROM arena_ab_runs
         WHERE optimized_run_id = ?1 ORDER BY id DESC LIMIT 1"
    };
    conn.query_row(sql, params![run_id], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()
        .ok()
        .flatten()
}

/// Context condition for a run that is the optimized side of a Context A/B
/// pair. Prefers the persisted full context hash and only falls back to the
/// legacy 240-char preview for older rows. Returns `None` for baseline runs.
fn ab_optimized_context_condition(conn: &Connection, run_id: i64) -> Option<String> {
    let (preview, full_hash) = ab_optimized_context_values(conn, run_id)?;
    if let Some(hash) = full_hash.filter(|h| !h.trim().is_empty()) {
        return Some(context_condition_from_full_hash(&hash));
    }
    Some(match preview {
        Some(p) => compute_context_condition(Some(&p)),
        None => "baseline".to_string(),
    })
}

fn ab_optimized_context_full_hash(conn: &Connection, run_id: i64) -> Option<String> {
    let (_, full_hash) = ab_optimized_context_values(conn, run_id)?;
    full_hash.filter(|h| !h.trim().is_empty())
}

#[derive(Clone)]
struct Job {
    task: BenchmarkTaskFull,
    model: String,
    attempt: i64,
    /// Micro-USD reserved from the shared spend ledger before the provider
    /// call (0 for agentic jobs, which reserve per turn inside agent_loop).
    reserved_micros: u64,
}

/// Enough for a model that thinks before it answers.
const MAX_OUTPUT_TOKENS: i64 = 32_768;

enum JobExecutionResult {
    Standard(Result<(ArenaResponse, VerificationOutcome)>),
    Agentic(Result<super::agent_loop::AgenticTaskResult>),
}

fn sanitize_error(msg: &str) -> String {
    msg.chars().take(400).collect()
}

pub fn cancel_run(conn: &Connection, run_id: i64) -> Result<bool> {
    let now = now_rfc3339();
    let updated = conn.execute(
        "UPDATE arena_runs SET status='cancelled', finished_at=?1
         WHERE id=?2 AND status IN ('queued','running')",
        params![now, run_id],
    )?;
    let token_cancelled = {
        let map = active_tokens().lock().unwrap();
        if let Some(tok) = map.get(&run_id) {
            tok.cancel();
            true
        } else {
            false
        }
    };
    Ok(updated > 0 || token_cancelled)
}

/// Execute a previously created run. Each completed (task, model, attempt)
/// result is inserted into `arena_results` immediately.
#[allow(dead_code)] // public runner entry point kept for callers without system context
pub async fn execute_run(
    db: Arc<Mutex<Connection>>,
    provider: Arc<dyn ArenaProvider>,
    run_id: i64,
    cancel: CancellationToken,
) -> Result<()> {
    execute_run_with_context(db, provider, run_id, None, cancel).await
}

/// Execute a previously created run with optional extra system context
/// prepended to each task evaluation.
pub async fn execute_run_with_context(
    db: Arc<Mutex<Connection>>,
    provider: Arc<dyn ArenaProvider>,
    run_id: i64,
    system_context: Option<String>,
    cancel: CancellationToken,
) -> Result<()> {
    execute_run_with_options(
        db,
        provider,
        run_id,
        system_context,
        cancel,
        false,
        "patch",
        8,
        false,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn execute_run_with_options(
    db: Arc<Mutex<Connection>>,
    provider: Arc<dyn ArenaProvider>,
    run_id: i64,
    system_context: Option<String>,
    cancel: CancellationToken,
    allow_local_exec: bool,
    execution_mode: &str,
    max_turns: u32,
    allow_draft_experimental: bool,
) -> Result<()> {
    let system_context = system_context
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let (run, tasks) = {
        let conn = db.lock().unwrap();
        let Some(run) = get_run(&conn, run_id)? else {
            return Err(anyhow!("arena run not found: {run_id}"));
        };
        let benchmark_id = run
            .benchmark_id
            .ok_or_else(|| anyhow!("arena run has no benchmark_id"))?;
        let tasks = get_full_tasks(&conn, benchmark_id)?;
        let now = now_rfc3339();
        conn.execute(
            "UPDATE arena_runs SET status='running', started_at=COALESCE(started_at,?1), finished_at=NULL
             WHERE id=?2",
            params![now, run_id],
        )?;
        (run, tasks)
    };
    let _ = tasks;

    let tasks = {
        let conn = db.lock().unwrap();
        get_full_tasks(&conn, run.benchmark_id.unwrap_or_default())?
    };
    if tasks.is_empty() {
        let conn = db.lock().unwrap();
        let now = now_rfc3339();
        conn.execute(
            "UPDATE arena_runs SET status='failed', finished_at=?1 WHERE id=?2",
            params![now, run_id],
        )?;
        return Err(anyhow!("benchmark has no tasks"));
    }

    let concurrency = run.concurrency.clamp(1, 32) as usize;
    let execution_mode = if execution_mode == "agentic" {
        "agentic"
    } else {
        "patch"
    }
    .to_string();
    let max_turns = max_turns.clamp(1, 20);
    let max_output_tokens_u32 = run.max_output_tokens as u32;
    // Apply the same validated-only task gate used by create_run so the
    // scheduled jobs always match the run's recorded request plan.
    let tasks: Vec<BenchmarkTaskFull> = if allow_draft_experimental {
        tasks
    } else {
        tasks
            .into_iter()
            .filter(|task| task.validation_status.eq_ignore_ascii_case("validated"))
            .collect()
    };
    if tasks.is_empty() {
        let conn = db.lock().unwrap();
        let now = now_rfc3339();
        conn.execute(
            "UPDATE arena_runs SET status='failed', finished_at=?1 WHERE id=?2",
            params![now, run_id],
        )?;
        return Err(anyhow!(
            "arena run {run_id} has no validated tasks to execute; run task validation first \
             or set allow_draft_experimental=true"
        ));
    }
    let mut jobs = Vec::new();
    for task in &tasks {
        for model in &run.models {
            for attempt in 1..=run.attempts_per_task {
                jobs.push(Job {
                    task: task.clone(),
                    model: model.clone(),
                    attempt,
                    reserved_micros: 0,
                });
            }
        }
    }
    let total_jobs = jobs.len();
    let mut next_idx = 0usize;
    let mut completed = 0i64;
    let mut ok_rows = 0i64;
    let mut error_rows = 0i64;
    let mut spent = 0.0f64;
    let mut budget_stopped = false;
    let mut cancelled = false;
    let mut skipped_models: HashSet<String> = HashSet::new();
    let semaphore = Arc::new(Semaphore::new(concurrency));
    let mut join_set: JoinSet<(Job, JobExecutionResult)> = JoinSet::new();
    let spend_limit = run.spend_limit_usd;
    let shared_spend_micros = Arc::new(AtomicU64::new(0));

    while next_idx < total_jobs || !join_set.is_empty() {
        if cancel.is_cancelled() {
            cancelled = true;
            join_set.abort_all();
            break;
        }
        while next_idx < total_jobs && join_set.len() < concurrency && !budget_stopped {
            let mut job = jobs[next_idx].clone();
            if skipped_models.contains(&job.model) {
                let conn = db.lock().unwrap();
                record_skipped_model_error(&conn, run_id, &job, SKIPPED_UNPRICED_MODEL_ERROR)?;
                conn.execute(
                    "UPDATE arena_runs SET completed_requests=?1, estimated_cost_usd=?2 WHERE id=?3",
                    params![completed + 1, spent, run_id],
                )?;
                drop(conn);
                completed += 1;
                error_rows += 1;
                next_idx += 1;
                continue;
            }
            let prompt = compose_prompt(&job.task);
            let arena_req = ArenaRequest {
                task_id: job.task.id,
                model: job.model.clone(),
                prompt,
                system_context: system_context.clone(),
                max_output_tokens: run.max_output_tokens as u32,
                task_key: format!(
                    "arena:{}:{}:{}:{}",
                    run_id, job.task.id, job.model, job.attempt
                ),
            };
            let job_agentic = execution_mode == "agentic"
                && job.task.verification_type == "git_patch_test"
                && allow_local_exec;
            if let Some(limit) = spend_limit {
                let limit_micros = usd_to_micros(limit);
                if job_agentic {
                    // The agentic loop enforces the hard cap per turn with its
                    // own atomic reservations; only avoid spawning hopeless
                    // jobs when the cap is already exhausted.
                    if shared_spend_micros.load(Ordering::SeqCst) >= limit_micros {
                        budget_stopped = true;
                        break;
                    }
                    if spend_limit_cost_estimate(provider.as_ref(), &arena_req).is_err() {
                        let conn = db.lock().unwrap();
                        record_skipped_model_error(
                            &conn,
                            run_id,
                            &job,
                            SKIPPED_UNPRICED_MODEL_ERROR,
                        )?;
                        conn.execute(
                            "UPDATE arena_runs SET completed_requests=?1, estimated_cost_usd=?2 WHERE id=?3",
                            params![completed + 1, spent, run_id],
                        )?;
                        drop(conn);
                        skipped_models.insert(job.model.clone());
                        completed += 1;
                        error_rows += 1;
                        next_idx += 1;
                        continue;
                    }
                } else {
                    // Hard pre-flight reservation: atomically reserve the
                    // estimated request cost BEFORE firing the provider call.
                    let est = match spend_limit_cost_estimate(provider.as_ref(), &arena_req) {
                        Ok(est) => est,
                        Err(_reason) => {
                            // Unknown pricing only skips this model; priced
                            // models in the same run continue normally.
                            let conn = db.lock().unwrap();
                            record_skipped_model_error(
                                &conn,
                                run_id,
                                &job,
                                SKIPPED_UNPRICED_MODEL_ERROR,
                            )?;
                            conn.execute(
                                "UPDATE arena_runs SET completed_requests=?1, estimated_cost_usd=?2 WHERE id=?3",
                                params![completed + 1, spent, run_id],
                            )?;
                            drop(conn);
                            skipped_models.insert(job.model.clone());
                            completed += 1;
                            error_rows += 1;
                            next_idx += 1;
                            continue;
                        }
                    };
                    let est_micros = usd_to_micros(est);
                    if !try_reserve_micros(&shared_spend_micros, est_micros, limit_micros) {
                        // Estimates are high. Requests that are still running
                        // may give back enough for this one.
                        budget_stopped = join_set.is_empty();
                        break;
                    }
                    job.reserved_micros = est_micros;
                }
            }
            let permit = tokio::select! {
                _ = cancel.cancelled() => {
                    cancelled = true;
                    break;
                }
                p = semaphore.clone().acquire_owned() => match p {
                    Ok(p) => p,
                    Err(_) => break,
                }
            };
            if cancelled {
                drop(permit);
                break;
            }
            let provider_clone = provider.clone();
            let cancel_clone = cancel.clone();
            let job_for_spawn = job.clone();
            let execution_mode_clone = execution_mode.clone();
            let system_context_clone = system_context.clone();
            let shared_spend_clone = shared_spend_micros.clone();
            join_set.spawn(async move {
                let by_agent = Harness::parse(&job_for_spawn.model).is_some();
                let agentic_eligible = !by_agent
                    && execution_mode_clone == "agentic"
                    && job_for_spawn.task.verification_type == "git_patch_test"
                    && allow_local_exec;
                let result = if agentic_eligible {
                    JobExecutionResult::Agentic(
                        super::agent_loop::run_agentic_task(
                            provider_clone,
                            job_for_spawn.task.clone(),
                            job_for_spawn.model.clone(),
                            run_id,
                            job_for_spawn.attempt,
                            max_turns,
                            max_output_tokens_u32,
                            system_context_clone,
                            &cancel_clone,
                            spend_limit,
                            &shared_spend_clone,
                        )
                        .await,
                    )
                } else {
                    // Check the answer here, so that slow tests do not hold the
                    // database and the page can follow the run.
                    let reply = if by_agent {
                        let task = job_for_spawn.task.clone();
                        super::harness::generate(arena_req, task, &cancel_clone).await
                    } else {
                        provider_clone.generate(arena_req, &cancel_clone).await
                    };
                    let answer = match reply {
                        Ok(resp) => {
                            let task = job_for_spawn.task.clone();
                            let text = resp.response_text.clone();
                            tokio::task::spawn_blocking(move || {
                                verify_task_with_options(&task, &text, allow_local_exec)
                            })
                            .await
                            .map(|outcome| (resp, outcome))
                            .map_err(|e| anyhow!("the check of this answer failed: {e}"))
                        }
                        Err(e) => Err(e),
                    };
                    JobExecutionResult::Standard(answer)
                };
                drop(permit);
                (job_for_spawn, result)
            });
            next_idx += 1;
        }
        if join_set.is_empty() {
            break;
        }
        let joined = tokio::select! {
            _ = cancel.cancelled() => {
                cancelled = true;
                join_set.abort_all();
                break;
            }
            r = join_set.join_next() => r,
        };
        let Some(joined) = joined else {
            break;
        };
        let (job, result) = match joined {
            Ok(v) => v,
            Err(_) => continue,
        };
        if cancel.is_cancelled() {
            cancelled = true;
            join_set.abort_all();
            break;
        }
        let conn = db.lock().unwrap();
        let now = now_rfc3339();
        match result {
            JobExecutionResult::Standard(Ok((resp, outcome))) => {
                let status = if outcome.passed { "passed" } else { "failed" };
                let verifier_json =
                    serde_json::to_string(&outcome).unwrap_or_else(|_| "{}".to_string());
                let cost = resp
                    .cost_usd
                    .or_else(|| {
                        pricing::estimate_cost_usd(
                            &resp.model,
                            resp.input_tokens,
                            resp.output_tokens,
                            0,
                            0,
                        )
                        .cost_usd
                    })
                    .unwrap_or(0.0);
                conn.execute(
                    "INSERT INTO arena_results (
                        run_id, task_id, model, attempt, status, response_text,
                        verifier_output_json, input_tokens, output_tokens, latency_ms,
                        cost_usd, error_message, created_at, served_model
                     ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,NULL,?12,?13)
                     ON CONFLICT(run_id, task_id, model, attempt) DO UPDATE SET
                        status=excluded.status, response_text=excluded.response_text,
                        verifier_output_json=excluded.verifier_output_json,
                        input_tokens=excluded.input_tokens, output_tokens=excluded.output_tokens,
                        latency_ms=excluded.latency_ms, cost_usd=excluded.cost_usd,
                        error_message=NULL, created_at=excluded.created_at,
                        served_model=excluded.served_model",
                    params![
                        run_id,
                        job.task.id,
                        job.model,
                        job.attempt,
                        status,
                        resp.response_text,
                        verifier_json,
                        resp.input_tokens,
                        resp.output_tokens,
                        resp.latency_ms,
                        cost,
                        now,
                        resp.model
                    ],
                )?;
                // Adjust the reservation by actual minus reserved (single net step).
                usd_adjust_micros(
                    &shared_spend_micros,
                    usd_to_micros(cost),
                    job.reserved_micros,
                );
                spent += cost;
                completed += 1;
                ok_rows += 1;
                conn.execute(
                    "UPDATE arena_runs SET completed_requests=?1, estimated_cost_usd=?2 WHERE id=?3",
                    params![completed, spent, run_id],
                )?;
            }
            JobExecutionResult::Standard(Err(e)) => {
                let msg = sanitize_error(&e.to_string());
                if msg.contains("cancelled") && cancel.is_cancelled() {
                    cancelled = true;
                    join_set.abort_all();
                    break;
                }
                let verifier_json = json!({
                    "passed": false,
                    "reason": "provider error",
                    "error": msg,
                })
                .to_string();
                // A failed request is free. A cut-off answer is not.
                let cut = e.downcast_ref::<crate::inference::TruncatedAnswer>();
                let cost = cut
                    .and_then(|c| {
                        c.cost_usd.or_else(|| {
                            pricing::estimate_cost_usd(
                                &c.model,
                                c.prompt_tokens,
                                c.completion_tokens,
                                0,
                                0,
                            )
                            .cost_usd
                        })
                    })
                    .unwrap_or(0.0);
                usd_adjust_micros(
                    &shared_spend_micros,
                    usd_to_micros(cost),
                    job.reserved_micros,
                );
                spent += cost;
                conn.execute(
                    "INSERT INTO arena_results (
                        run_id, task_id, model, attempt, status, response_text,
                        verifier_output_json, input_tokens, output_tokens, latency_ms,
                        cost_usd, error_message, created_at, served_model
                     ) VALUES (?1,?2,?3,?4,'error',NULL,?5,?8,?9,?10,?11,?6,?7,?12)
                     ON CONFLICT(run_id, task_id, model, attempt) DO UPDATE SET
                        status='error', response_text=NULL,
                        verifier_output_json=excluded.verifier_output_json,
                        input_tokens=excluded.input_tokens, output_tokens=excluded.output_tokens,
                        latency_ms=excluded.latency_ms, cost_usd=excluded.cost_usd,
                        error_message=excluded.error_message, created_at=excluded.created_at,
                        served_model=excluded.served_model",
                    params![
                        run_id,
                        job.task.id,
                        job.model,
                        job.attempt,
                        verifier_json,
                        msg,
                        now,
                        cut.map_or(0, |c| c.prompt_tokens),
                        cut.map_or(0, |c| c.completion_tokens),
                        cut.map_or(0, |c| c.latency_ms),
                        cost,
                        cut.map(|c| c.model.as_str())
                    ],
                )?;
                completed += 1;
                error_rows += 1;
                conn.execute(
                    "UPDATE arena_runs SET completed_requests=?1, estimated_cost_usd=?2 WHERE id=?3",
                    params![completed, spent, run_id],
                )?;
            }
            JobExecutionResult::Agentic(Ok(agentic)) => {
                let status = if agentic.passed { "passed" } else { "failed" };
                conn.execute(
                    "INSERT INTO arena_results (
                        run_id, task_id, model, attempt, status, response_text,
                        verifier_output_json, input_tokens, output_tokens, latency_ms,
                        cost_usd, error_message, created_at
                     ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,NULL,?12)
                     ON CONFLICT(run_id, task_id, model, attempt) DO UPDATE SET
                        status=excluded.status, response_text=excluded.response_text,
                        verifier_output_json=excluded.verifier_output_json,
                        input_tokens=excluded.input_tokens, output_tokens=excluded.output_tokens,
                        latency_ms=excluded.latency_ms, cost_usd=excluded.cost_usd,
                        error_message=NULL, created_at=excluded.created_at",
                    params![
                        run_id,
                        job.task.id,
                        job.model,
                        job.attempt,
                        status,
                        agentic.response_text,
                        agentic.verifier_output_json,
                        agentic.input_tokens,
                        agentic.output_tokens,
                        agentic.latency_ms,
                        agentic.cost_usd,
                        now
                    ],
                )?;
                spent += agentic.cost_usd;
                completed += 1;
                ok_rows += 1;
                if agentic.budget_exceeded {
                    // Any job stopped by the spend cap makes the run
                    // "budget_exhausted" (never "completed").
                    budget_stopped = true;
                }
                conn.execute(
                    "UPDATE arena_runs SET completed_requests=?1, estimated_cost_usd=?2 WHERE id=?3",
                    params![completed, spent, run_id],
                )?;
            }
            JobExecutionResult::Agentic(Err(e)) => {
                let msg = sanitize_error(&e.to_string());
                if msg.contains("cancelled") && cancel.is_cancelled() {
                    cancelled = true;
                    join_set.abort_all();
                    break;
                }
                let verifier_json = json!({
                    "passed": false,
                    "reason": "agentic execution error",
                    "error": msg,
                })
                .to_string();
                conn.execute(
                    "INSERT INTO arena_results (
                        run_id, task_id, model, attempt, status, response_text,
                        verifier_output_json, input_tokens, output_tokens, latency_ms,
                        cost_usd, error_message, created_at
                     ) VALUES (?1,?2,?3,?4,'error',NULL,?5,0,0,0,0.0,?6,?7)
                     ON CONFLICT(run_id, task_id, model, attempt) DO UPDATE SET
                        status='error', response_text=NULL,
                        verifier_output_json=excluded.verifier_output_json,
                        input_tokens=0, output_tokens=0, latency_ms=0, cost_usd=0.0,
                        error_message=excluded.error_message, created_at=excluded.created_at",
                    params![
                        run_id,
                        job.task.id,
                        job.model,
                        job.attempt,
                        verifier_json,
                        msg,
                        now
                    ],
                )?;
                completed += 1;
                error_rows += 1;
                conn.execute(
                    "UPDATE arena_runs SET completed_requests=?1, estimated_cost_usd=?2 WHERE id=?3",
                    params![completed, spent, run_id],
                )?;
            }
        }
        drop(conn);
    }

    let conn = db.lock().unwrap();
    let now = now_rfc3339();
    // Explicit terminal run status:
    // - "cancelled": the run was cancelled.
    // - "budget_exhausted": any job was stopped by the spend cap.
    // - "provider_failure": every attempted job errored due to provider errors.
    // - "partially_completed": some jobs finished, others errored or were skipped.
    // - "completed": only when all scheduled requests finished normally.
    let skipped = total_jobs as i64 - completed;
    let status = if cancelled || cancel.is_cancelled() {
        "cancelled"
    } else if budget_stopped {
        "budget_exhausted"
    } else if ok_rows == 0 && error_rows > 0 {
        "provider_failure"
    } else if error_rows > 0 || skipped > 0 {
        "partially_completed"
    } else {
        "completed"
    };
    conn.execute(
        "UPDATE arena_runs SET status=?1, completed_requests=?2, estimated_cost_usd=?3,
            finished_at=?4 WHERE id=?5",
        params![status, completed, spent, now, run_id],
    )?;
    Ok(())
}

#[cfg(test)]
pub async fn run_arena(
    db: Arc<Mutex<Connection>>,
    provider: Arc<dyn ArenaProvider>,
    req: StartArenaRequest,
    cancel: CancellationToken,
) -> Result<ArenaRunDetail> {
    run_arena_with_context(db, provider, req, None, cancel).await
}

#[cfg(test)]
pub async fn run_arena_with_context(
    db: Arc<Mutex<Connection>>,
    provider: Arc<dyn ArenaProvider>,
    req: StartArenaRequest,
    system_context: Option<String>,
    cancel: CancellationToken,
) -> Result<ArenaRunDetail> {
    let run_id = {
        let conn = db.lock().unwrap();
        create_run(&conn, &req)?
    };
    execute_run_with_options(
        db.clone(),
        provider,
        run_id,
        system_context,
        cancel,
        req.allow_local_exec,
        req.normalized_execution_mode(),
        req.normalized_max_turns(),
        req.allow_draft_experimental,
    )
    .await?;
    let conn = db.lock().unwrap();
    get_run_detail(&conn, run_id)?.ok_or_else(|| anyhow!("arena run not found after execution"))
}

#[allow(clippy::too_many_arguments)]
fn spawn_created_run(
    db: Arc<Mutex<Connection>>,
    provider: Arc<dyn ArenaProvider>,
    run_id: i64,
    system_context: Option<String>,
    cancel: CancellationToken,
    allow_local_exec: bool,
    execution_mode: String,
    max_turns: u32,
    allow_draft_experimental: bool,
) {
    active_tokens()
        .lock()
        .unwrap()
        .insert(run_id, cancel.clone());
    let db2 = db.clone();
    tokio::spawn(async move {
        let result = execute_run_with_options(
            db2.clone(),
            provider,
            run_id,
            system_context,
            cancel,
            allow_local_exec,
            &execution_mode,
            max_turns,
            allow_draft_experimental,
        )
        .await;
        if let Err(e) = result {
            let conn = db2.lock().unwrap();
            let now = now_rfc3339();
            let _ = conn.execute(
                "UPDATE arena_runs SET status='failed', finished_at=?1 WHERE id=?2",
                params![now, run_id],
            );
            let _ = e;
        }
        active_tokens().lock().unwrap().remove(&run_id);
    });
}

pub async fn start_arena_run(
    db: Arc<Mutex<Connection>>,
    provider: Arc<dyn ArenaProvider>,
    req: StartArenaRequest,
    cancel: CancellationToken,
) -> Result<i64> {
    start_arena_run_with_context(db, provider, req, None, cancel).await
}

pub async fn start_arena_run_with_context(
    db: Arc<Mutex<Connection>>,
    provider: Arc<dyn ArenaProvider>,
    req: StartArenaRequest,
    system_context: Option<String>,
    cancel: CancellationToken,
) -> Result<i64> {
    let allow_local_exec = req.allow_local_exec;
    let execution_mode = req.normalized_execution_mode().to_string();
    let max_turns = req.normalized_max_turns();
    let allow_draft_experimental = req.allow_draft_experimental;
    let run_id = {
        let conn = db.lock().unwrap();
        create_run(&conn, &req)?
    };
    spawn_created_run(
        db,
        provider,
        run_id,
        system_context,
        cancel,
        allow_local_exec,
        execution_mode,
        max_turns,
        allow_draft_experimental,
    );
    Ok(run_id)
}

#[derive(Debug)]
pub enum AbRunError {
    BadRequest(String),
    NotFound(String),
    Internal(anyhow::Error),
}

impl std::fmt::Display for AbRunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AbRunError::BadRequest(msg) | AbRunError::NotFound(msg) => write!(f, "{msg}"),
            AbRunError::Internal(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for AbRunError {}

/// Four independent evaluation-integrity states plus the derived validity
/// flags for quality and cost comparisons. Quality validity is explicitly
/// decoupled from pricing availability: a sound quality comparison stays
/// valid even when model pricing is unknown.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct EvaluationIntegrityStates {
    /// Both runs reached `"completed"` with zero provider errors and zero
    /// skipped tasks.
    pub executed: bool,
    /// Baseline and optimized runs share identical `benchmark_id`,
    /// `max_output_tokens`, `attempts_per_task`, `execution_mode`, and
    /// requested `models` (differing only on the intended context
    /// intervention).
    pub comparable: bool,
    /// `executed && comparable && matched_evaluated_tasks >= 5`.
    pub informative: bool,
    /// `attempts_per_task >= 2` on both runs.
    pub replicated: bool,
    /// `executed && comparable && matched_evaluated_tasks > 0`, independent of
    /// pricing availability.
    pub quality_comparison_valid: bool,
    /// `quality_comparison_valid` AND all evaluated responses have known
    /// pricing (no unknown/missing `$0` on non-free models).
    pub cost_comparison_valid: bool,
}

/// Minimum number of matched evaluated tasks for an informative comparison.
const INFORMATIVE_MIN_MATCHED_TASKS: i64 = 5;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AbModelComparison {
    pub model: String,
    pub baseline_attempts: i64,
    pub baseline_passed: i64,
    pub optimized_attempts: i64,
    pub optimized_passed: i64,
    pub baseline_pass_rate: f64,
    pub optimized_pass_rate: f64,
    pub pass_rate_delta: f64,
    pub baseline_median_latency_ms: Option<f64>,
    pub optimized_median_latency_ms: Option<f64>,
    pub latency_delta_ms: Option<f64>,
    pub baseline_cost_usd: f64,
    pub optimized_cost_usd: f64,
    pub cost_delta_usd: f64,
    pub baseline_completed_responses: i64,
    pub baseline_failed: i64,
    pub baseline_errors: i64,
    pub baseline_skipped: i64,
    pub baseline_evaluation_coverage: f64,
    pub baseline_evaluated_pass_rate: Option<f64>,
    pub optimized_completed_responses: i64,
    pub optimized_failed: i64,
    pub optimized_errors: i64,
    pub optimized_skipped: i64,
    pub optimized_evaluation_coverage: f64,
    pub optimized_evaluated_pass_rate: Option<f64>,
    pub matched_evaluated_tasks: i64,
    pub paired_baseline_pass_rate: Option<f64>,
    pub paired_optimized_pass_rate: Option<f64>,
    pub paired_pass_rate_delta: Option<f64>,
    pub comparison_conclusive: bool,
    pub cost_comparison_valid: bool,
    pub inconclusive_reason: Option<String>,
    #[serde(default)]
    pub integrity: EvaluationIntegrityStates,
    #[serde(default)]
    pub quality_comparison_valid: bool,
    #[serde(default)]
    pub evaluation_caveats: Vec<String>,
    #[serde(default)]
    pub baseline_provider_reliability: f64,
    #[serde(default)]
    pub optimized_provider_reliability: f64,
    #[serde(default)]
    pub baseline_truncation_count: i64,
    #[serde(default)]
    pub baseline_truncation_rate: f64,
    #[serde(default)]
    pub optimized_truncation_count: i64,
    #[serde(default)]
    pub optimized_truncation_rate: f64,
    /// `sum(optimized.input_tokens) - sum(baseline.input_tokens)` over matched
    /// evaluated tasks.
    #[serde(default)]
    pub context_overhead_input_tokens: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AbTaskComparisonCell {
    pub task_id: i64,
    pub task_title: String,
    pub category: Option<String>,
    pub difficulty: Option<String>,
    pub model: String,
    pub baseline_attempts: i64,
    pub baseline_passed: i64,
    pub baseline_failed: i64,
    pub baseline_errors: i64,
    pub baseline_pass_rate: f64,
    pub baseline_latest_status: Option<String>,
    pub baseline_median_latency_ms: Option<f64>,
    pub baseline_cost_usd: f64,
    pub optimized_attempts: i64,
    pub optimized_passed: i64,
    pub optimized_failed: i64,
    pub optimized_errors: i64,
    pub optimized_pass_rate: f64,
    pub optimized_latest_status: Option<String>,
    pub optimized_median_latency_ms: Option<f64>,
    pub optimized_cost_usd: f64,
    pub pass_rate_delta: f64,
    pub latency_delta_ms: Option<f64>,
    pub cost_delta_usd: f64,
    pub outcome: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextAbRunSummary {
    pub id: i64,
    pub benchmark_id: i64,
    pub benchmark_name: Option<String>,
    pub baseline_run_id: i64,
    pub optimized_run_id: i64,
    pub artifact_id: Option<i64>,
    pub artifact_title: Option<String>,
    pub context_preview: Option<String>,
    pub status: String,
    pub models: Vec<String>,
    pub baseline_pass_rate: f64,
    pub optimized_pass_rate: f64,
    pub pass_rate_delta: f64,
    pub baseline_median_latency_ms: Option<f64>,
    pub optimized_median_latency_ms: Option<f64>,
    pub latency_delta_ms: Option<f64>,
    pub baseline_cost_usd: f64,
    pub optimized_cost_usd: f64,
    pub cost_delta_usd: f64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextAbRunDetail {
    pub id: i64,
    pub benchmark_id: i64,
    pub benchmark_name: Option<String>,
    pub artifact_id: Option<i64>,
    pub artifact_title: Option<String>,
    pub context_preview: Option<String>,
    pub status: String,
    pub created_at: String,
    pub baseline_run: ArenaRun,
    pub optimized_run: ArenaRun,
    pub baseline_pass_rate: f64,
    pub optimized_pass_rate: f64,
    pub pass_rate_delta: f64,
    pub baseline_cost_usd: f64,
    pub optimized_cost_usd: f64,
    pub cost_delta_usd: f64,
    pub baseline_completed_responses: i64,
    pub baseline_failed: i64,
    pub baseline_errors: i64,
    pub baseline_skipped: i64,
    pub baseline_evaluation_coverage: f64,
    pub baseline_evaluated_pass_rate: Option<f64>,
    pub optimized_completed_responses: i64,
    pub optimized_failed: i64,
    pub optimized_errors: i64,
    pub optimized_skipped: i64,
    pub optimized_evaluation_coverage: f64,
    pub optimized_evaluated_pass_rate: Option<f64>,
    pub matched_evaluated_tasks: i64,
    pub paired_baseline_pass_rate: Option<f64>,
    pub paired_optimized_pass_rate: Option<f64>,
    pub paired_pass_rate_delta: Option<f64>,
    pub comparison_conclusive: bool,
    pub cost_comparison_valid: bool,
    pub inconclusive_reason: Option<String>,
    #[serde(default)]
    pub integrity: EvaluationIntegrityStates,
    #[serde(default)]
    pub quality_comparison_valid: bool,
    #[serde(default)]
    pub evaluation_caveats: Vec<String>,
    pub models: Vec<AbModelComparison>,
    pub tasks: Vec<ArenaTaskInfo>,
    pub matrix: Vec<AbTaskComparisonCell>,
}

#[derive(Debug, Clone)]
pub struct CreatedAbRun {
    pub response: StartContextAbResponse,
    pub system_context: String,
}

struct AbRowMeta {
    id: i64,
    benchmark_id: i64,
    benchmark_name: Option<String>,
    baseline_run_id: i64,
    optimized_run_id: i64,
    artifact_id: Option<i64>,
    artifact_title: Option<String>,
    context_preview: Option<String>,
    created_at: String,
}

struct SideStats {
    attempts: i64,
    passed: i64,
    failed: i64,
    errors: i64,
    completed_responses: i64,
    skipped: i64,
    evaluation_coverage: f64,
    evaluated_pass_rate: Option<f64>,
    pass_rate: f64,
    median_latency_ms: Option<f64>,
    cost_usd: f64,
    latest_status: Option<String>,
    missing_cost: bool,
    truncation_count: i64,
}

fn row_is_truncated(r: &ArenaResultRow) -> bool {
    r.error_message
        .as_deref()
        .map(|m| {
            let lower = m.to_ascii_lowercase();
            lower.contains("finish_reason=length") || lower.contains("truncated")
        })
        .unwrap_or(false)
}

fn median_f64(values: &[f64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) {
        Some((sorted[mid - 1] + sorted[mid]) / 2.0)
    } else {
        Some(sorted[mid])
    }
}

fn row_has_known_cost(r: &ArenaResultRow) -> bool {
    r.cost_usd.is_finite() && (r.cost_usd > 0.0 || model_is_explicitly_free(&r.model))
}

fn summarize_side<'a, I>(rows: I, scheduled: i64) -> SideStats
where
    I: IntoIterator<Item = &'a ArenaResultRow>,
{
    let mut attempts = 0i64;
    let mut passed = 0i64;
    let mut failed = 0i64;
    let mut errors = 0i64;
    let mut latencies = Vec::new();
    let mut cost_usd = 0.0f64;
    let mut latest_status = None;
    let mut missing_cost = false;
    let mut truncation_count = 0i64;

    for r in rows {
        if !matches!(r.status.as_str(), "passed" | "failed" | "error") {
            continue;
        }
        attempts += 1;
        latest_status = Some(r.status.clone());
        cost_usd += r.cost_usd;
        if row_is_truncated(r) {
            truncation_count += 1;
        }
        match r.status.as_str() {
            "passed" => {
                passed += 1;
                latencies.push(r.latency_ms as f64);
                if !row_has_known_cost(r) {
                    missing_cost = true;
                }
            }
            "failed" => {
                failed += 1;
                latencies.push(r.latency_ms as f64);
                if !row_has_known_cost(r) {
                    missing_cost = true;
                }
            }
            "error" => {
                errors += 1;
            }
            _ => {}
        }
    }

    let pass_rate = if attempts > 0 {
        passed as f64 / attempts as f64
    } else {
        0.0
    };
    let completed_responses = passed + failed;
    let scheduled = scheduled.max(0);
    let skipped = (scheduled - attempts).max(0);
    let evaluation_coverage = if scheduled > 0 {
        completed_responses as f64 / scheduled as f64
    } else {
        0.0
    };
    let evaluated_pass_rate = if completed_responses > 0 {
        Some(passed as f64 / completed_responses as f64)
    } else {
        None
    };

    SideStats {
        attempts,
        passed,
        failed,
        errors,
        completed_responses,
        skipped,
        evaluation_coverage,
        evaluated_pass_rate,
        pass_rate,
        median_latency_ms: median_f64(&latencies),
        cost_usd,
        latest_status,
        missing_cost,
        truncation_count,
    }
}

fn scheduled_for_model(run: &ArenaRun, model: &str) -> i64 {
    let model_count = run.models.len() as i64;
    if model_count <= 0 || !run.models.iter().any(|m| m == model) {
        0
    } else {
        run.total_requests.max(0) / model_count
    }
}

fn paired_metrics<K, F>(
    baseline_rows: &[&ArenaResultRow],
    optimized_rows: &[&ArenaResultRow],
    key: F,
) -> (i64, Option<f64>, Option<f64>, Option<f64>)
where
    K: std::hash::Hash + Eq,
    F: Fn(&ArenaResultRow) -> K,
{
    let mut baseline: HashMap<K, (i64, i64)> = HashMap::new();
    for r in baseline_rows {
        if matches!(r.status.as_str(), "passed" | "failed") {
            let entry = baseline.entry(key(r)).or_insert((0, 0));
            entry.1 += 1;
            if r.status == "passed" {
                entry.0 += 1;
            }
        }
    }
    let mut optimized: HashMap<K, (i64, i64)> = HashMap::new();
    for r in optimized_rows {
        if matches!(r.status.as_str(), "passed" | "failed") {
            let entry = optimized.entry(key(r)).or_insert((0, 0));
            entry.1 += 1;
            if r.status == "passed" {
                entry.0 += 1;
            }
        }
    }
    let mut matched = 0i64;
    let mut baseline_passed = 0i64;
    let mut baseline_completed = 0i64;
    let mut optimized_passed = 0i64;
    let mut optimized_completed = 0i64;
    for (k, &(b_passed, b_completed)) in &baseline {
        if let Some(&(o_passed, o_completed)) = optimized.get(k) {
            matched += 1;
            baseline_passed += b_passed;
            baseline_completed += b_completed;
            optimized_passed += o_passed;
            optimized_completed += o_completed;
        }
    }
    let paired_baseline = if baseline_completed > 0 {
        Some(baseline_passed as f64 / baseline_completed as f64)
    } else {
        None
    };
    let paired_optimized = if optimized_completed > 0 {
        Some(optimized_passed as f64 / optimized_completed as f64)
    } else {
        None
    };
    let paired_delta = delta_opt(paired_baseline, paired_optimized);
    (matched, paired_baseline, paired_optimized, paired_delta)
}

/// `sum(optimized.input_tokens) - sum(baseline.input_tokens)` over keys that
/// have an evaluated (passed/failed) outcome on both sides.
fn paired_context_overhead_input_tokens<K, F>(
    baseline_rows: &[&ArenaResultRow],
    optimized_rows: &[&ArenaResultRow],
    key: F,
) -> i64
where
    K: std::hash::Hash + Eq,
    F: Fn(&ArenaResultRow) -> K,
{
    let mut baseline_sums: HashMap<K, i64> = HashMap::new();
    for r in baseline_rows {
        if matches!(r.status.as_str(), "passed" | "failed") {
            *baseline_sums.entry(key(r)).or_insert(0) += r.input_tokens;
        }
    }
    let mut optimized_sums: HashMap<K, i64> = HashMap::new();
    for r in optimized_rows {
        if matches!(r.status.as_str(), "passed" | "failed") {
            *optimized_sums.entry(key(r)).or_insert(0) += r.input_tokens;
        }
    }
    let mut overhead = 0i64;
    for (k, baseline_tokens) in &baseline_sums {
        if let Some(optimized_tokens) = optimized_sums.get(k) {
            overhead += optimized_tokens - baseline_tokens;
        }
    }
    overhead
}

struct ComparisonFlags {
    integrity: EvaluationIntegrityStates,
    quality_comparison_valid: bool,
    comparison_conclusive: bool,
    cost_comparison_valid: bool,
    inconclusive_reason: Option<String>,
    caveats: Vec<String>,
}

/// `completed_responses / attempts` (0 when there are no recorded attempts).
fn provider_reliability(stats: &SideStats) -> f64 {
    if stats.attempts > 0 {
        stats.completed_responses as f64 / stats.attempts as f64
    } else {
        0.0
    }
}

/// Truncated responses divided by all recorded attempts (0 when empty).
fn truncation_rate(stats: &SideStats) -> f64 {
    if stats.attempts > 0 {
        stats.truncation_count as f64 / stats.attempts as f64
    } else {
        0.0
    }
}

/// Configuration dimensions in which baseline and optimized runs differ.
/// An empty list means the two runs are directly comparable (they differ only
/// on the intended context intervention).
fn run_configuration_differences(baseline_run: &ArenaRun, optimized_run: &ArenaRun) -> Vec<String> {
    let mut diffs = Vec::new();
    if baseline_run.benchmark_id != optimized_run.benchmark_id {
        diffs.push(format!(
            "benchmark_id (baseline={:?}, optimized={:?})",
            baseline_run.benchmark_id, optimized_run.benchmark_id
        ));
    }
    if baseline_run.max_output_tokens != optimized_run.max_output_tokens {
        diffs.push(format!(
            "max_output_tokens (baseline={}, optimized={})",
            baseline_run.max_output_tokens, optimized_run.max_output_tokens
        ));
    }
    if baseline_run.attempts_per_task != optimized_run.attempts_per_task {
        diffs.push(format!(
            "attempts_per_task (baseline={}, optimized={})",
            baseline_run.attempts_per_task, optimized_run.attempts_per_task
        ));
    }
    let baseline_mode = run_execution_mode(baseline_run);
    let optimized_mode = run_execution_mode(optimized_run);
    if baseline_mode != optimized_mode {
        diffs.push(format!(
            "execution_mode (baseline={}, optimized={})",
            baseline_mode, optimized_mode
        ));
    }
    let mut baseline_models: Vec<String> = baseline_run
        .models
        .iter()
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .collect();
    baseline_models.sort();
    baseline_models.dedup();
    let mut optimized_models: Vec<String> = optimized_run
        .models
        .iter()
        .map(|m| m.trim().to_string())
        .filter(|m| !m.is_empty())
        .collect();
    optimized_models.sort();
    optimized_models.dedup();
    if baseline_models != optimized_models {
        diffs.push(format!(
            "models (baseline=[{}], optimized=[{}])",
            baseline_models.join(", "),
            optimized_models.join(", ")
        ));
    }
    diffs
}

/// Compute the four independent evaluation-integrity states and the derived
/// validity flags. Quality validity is decoupled from pricing availability:
/// a completed, comparable comparison with at least one matched evaluated task
/// is a valid quality comparison even when costs are unknown. The legacy
/// `comparison_conclusive` flag additionally requires known pricing so
/// historical consumers keep seeing cost-inconclusive comparisons as
/// inconclusive; the reason is documented in `inconclusive_reason`.
fn comparison_flags(
    baseline_run: &ArenaRun,
    optimized_run: &ArenaRun,
    baseline: &SideStats,
    optimized: &SideStats,
    matched_evaluated_tasks: i64,
) -> ComparisonFlags {
    let config_differences = run_configuration_differences(baseline_run, optimized_run);
    let comparable = config_differences.is_empty();
    let executed = baseline_run.status == "completed"
        && optimized_run.status == "completed"
        && baseline.errors == 0
        && optimized.errors == 0
        && baseline.skipped == 0
        && optimized.skipped == 0;
    let replicated = baseline_run.attempts_per_task >= 2 && optimized_run.attempts_per_task >= 2;
    let missing_cost = baseline.missing_cost || optimized.missing_cost;
    let quality_comparison_valid = executed && comparable && matched_evaluated_tasks > 0;
    let cost_comparison_valid = quality_comparison_valid && !missing_cost;
    let informative =
        executed && comparable && matched_evaluated_tasks >= INFORMATIVE_MIN_MATCHED_TASKS;
    let comparison_conclusive = quality_comparison_valid && cost_comparison_valid;
    let integrity = EvaluationIntegrityStates {
        executed,
        comparable,
        informative,
        replicated,
        quality_comparison_valid,
        cost_comparison_valid,
    };
    let mut caveats = Vec::new();
    if quality_comparison_valid && matched_evaluated_tasks < INFORMATIVE_MIN_MATCHED_TASKS {
        caveats.push(format!(
            "Small sample (n={} matched tasks): executed and comparable, but insufficient sample size for broad conclusions.",
            matched_evaluated_tasks
        ));
    }
    if !replicated {
        caveats.push(
            "Single attempt per task (attempts_per_task < 2): results are not replicated; pass/fail noise is not averaged out."
                .to_string(),
        );
    }
    let inconclusive_reason = if comparison_conclusive {
        None
    } else {
        let mut issues = Vec::new();
        if baseline_run.status != "completed" || optimized_run.status != "completed" {
            issues.push(format!(
                "baseline status '{}' and optimized status '{}'",
                baseline_run.status, optimized_run.status
            ));
        }
        if baseline.errors > 0 || optimized.errors > 0 {
            issues.push(format!(
                "{} baseline provider error(s) and {} optimized provider error(s)",
                baseline.errors, optimized.errors
            ));
        }
        if baseline.skipped > 0 || optimized.skipped > 0 {
            issues.push(format!(
                "{} baseline skipped task(s) and {} optimized skipped task(s)",
                baseline.skipped, optimized.skipped
            ));
        }
        if !comparable {
            issues.push(format!(
                "baseline and optimized runs are not comparable (experimental configuration differs: {})",
                config_differences.join("; ")
            ));
        }
        if matched_evaluated_tasks == 0 {
            issues.push("no tasks had verifiable responses on both sides".to_string());
        }
        if missing_cost {
            issues.push("missing cost data for one or more evaluated responses".to_string());
        }
        if issues.is_empty() {
            issues.push("comparison requirements were not met".to_string());
        }
        Some(format!(
            "Incomplete comparison: {}; cost and pass-rate deltas are inconclusive.",
            issues.join("; ")
        ))
    };
    ComparisonFlags {
        integrity,
        quality_comparison_valid,
        comparison_conclusive,
        cost_comparison_valid,
        inconclusive_reason,
        caveats,
    }
}

fn combined_ab_status(baseline: &str, optimized: &str) -> String {
    if baseline == "running"
        || optimized == "running"
        || baseline == "queued"
        || optimized == "queued"
    {
        if baseline == "queued" && optimized == "queued" {
            return "queued".to_string();
        }
        return "running".to_string();
    }
    if baseline == "completed" && optimized == "completed" {
        return "completed".to_string();
    }
    if baseline == "failed" || optimized == "failed" {
        return "failed".to_string();
    }
    if baseline == "cancelled" || optimized == "cancelled" {
        return "cancelled".to_string();
    }
    if baseline == "budget_exhausted" || optimized == "budget_exhausted" {
        return "budget_exhausted".to_string();
    }
    if baseline == "provider_failure" || optimized == "provider_failure" {
        return "provider_failure".to_string();
    }
    "partially_completed".to_string()
}

fn make_context_preview(content: &str) -> String {
    const MAX_CHARS: usize = 240;
    let trimmed = content.trim();
    let count = trimmed.chars().count();
    if count <= MAX_CHARS {
        trimmed.to_string()
    } else {
        let mut s: String = trimmed.chars().take(MAX_CHARS).collect();
        s.push_str("...");
        s
    }
}

fn load_run_results(conn: &Connection, run_id: i64) -> Result<Vec<ArenaResultRow>> {
    let mut stmt = conn.prepare(
        "SELECT id, run_id, task_id, model, attempt, status, response_text, verifier_output_json,
                input_tokens, output_tokens, latency_ms, cost_usd, error_message, created_at,
                served_model
         FROM arena_results WHERE run_id = ?1 ORDER BY id ASC",
    )?;
    let rows = stmt.query_map(params![run_id], row_to_result)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn ordered_ab_models(baseline: &ArenaRun, optimized: &ArenaRun) -> Vec<String> {
    let mut models = Vec::new();
    for m in baseline.models.iter().chain(optimized.models.iter()) {
        if !models.iter().any(|existing| existing == m) {
            models.push(m.clone());
        }
    }
    models
}

fn delta_opt(baseline: Option<f64>, optimized: Option<f64>) -> Option<f64> {
    match (baseline, optimized) {
        (Some(b), Some(o)) => Some(o - b),
        _ => None,
    }
}

pub fn create_ab_run(
    conn: &Connection,
    req: &StartContextAbRequest,
) -> std::result::Result<CreatedAbRun, AbRunError> {
    apply_ab_migration(conn).map_err(AbRunError::Internal)?;
    ensure_arena_identity_columns(conn).map_err(AbRunError::Internal)?;

    let custom_ctx = req
        .optimized_context
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if req.artifact_id.is_none() && custom_ctx.is_none() {
        return Err(AbRunError::BadRequest(
            "either artifact_id or non-empty optimized_context is required".to_string(),
        ));
    }

    let benchmark_exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM benchmarks WHERE id = ?1",
            params![req.benchmark_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(|e| AbRunError::Internal(e.into()))?;
    if benchmark_exists.is_none() {
        return Err(AbRunError::NotFound(format!(
            "benchmark {} not found",
            req.benchmark_id
        )));
    }

    let mut fetched_title: Option<String> = None;
    let mut fetched_content: Option<String> = None;
    if let Some(artifact_id) = req.artifact_id {
        let has_artifacts_table: bool = conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name='generated_artifacts' LIMIT 1",
                [],
                |_| Ok(()),
            )
            .is_ok();
        if !has_artifacts_table {
            return Err(AbRunError::NotFound(format!(
                "artifact {artifact_id} not found"
            )));
        }
        let row: Option<(String, String)> = conn
            .query_row(
                "SELECT title, content FROM generated_artifacts WHERE id = ?1",
                params![artifact_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(|e| AbRunError::Internal(e.into()))?;
        let Some((title, content)) = row else {
            return Err(AbRunError::NotFound(format!(
                "artifact {artifact_id} not found"
            )));
        };
        fetched_title = Some(title);
        fetched_content = Some(content);
    }

    let artifact_ctx = fetched_content
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let system_context = custom_ctx.or(artifact_ctx).ok_or_else(|| {
        AbRunError::BadRequest("artifact content and optimized_context are both empty".to_string())
    })?;

    if let Some(limit) = req.spend_limit_usd {
        if !limit.is_finite() || limit < 0.0 {
            return Err(AbRunError::BadRequest(
                "spend_limit_usd must be a non-negative number".to_string(),
            ));
        }
    }

    let per_run_spend = req.spend_limit_usd.map(|v| v / 2.0);
    let base_req = StartArenaRequest {
        benchmark_id: req.benchmark_id,
        models: req.models.clone(),
        attempts_per_task: req.attempts_per_task,
        concurrency: req.concurrency,
        max_output_tokens: req.max_output_tokens,
        spend_limit_usd: per_run_spend,
        allow_local_exec: req.allow_local_exec,
        execution_mode: None,
        max_turns: None,
        // A/B context comparisons are an explicitly opt-in experimental flow
        // and keep their historical behavior of scheduling non-validated tasks.
        allow_draft_experimental: true,
    };

    let artifact_title = req
        .context_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or(fetched_title);
    let context_preview = make_context_preview(&system_context);
    let full_context_hash = compute_full_context_hash(Some(&system_context));
    let now = now_rfc3339();

    let tx = conn
        .unchecked_transaction()
        .map_err(|e| AbRunError::Internal(e.into()))?;
    let baseline_run_id = create_run_with_context(&tx, &base_req, None)
        .map_err(|e| AbRunError::BadRequest(e.to_string()))?;
    let optimized_run_id = create_run_with_context(&tx, &base_req, Some(&system_context))
        .map_err(|e| AbRunError::BadRequest(e.to_string()))?;

    tx.execute(
        "INSERT INTO arena_ab_runs (
            benchmark_id, baseline_run_id, optimized_run_id, artifact_id,
            artifact_title, context_preview, created_at, full_context_hash
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            req.benchmark_id,
            baseline_run_id,
            optimized_run_id,
            req.artifact_id,
            artifact_title,
            context_preview,
            now,
            full_context_hash
        ],
    )
    .map_err(|e| AbRunError::Internal(e.into()))?;
    let id = tx.last_insert_rowid();
    tx.commit().map_err(|e| AbRunError::Internal(e.into()))?;

    Ok(CreatedAbRun {
        response: StartContextAbResponse {
            id,
            benchmark_id: req.benchmark_id,
            baseline_run_id,
            optimized_run_id,
            artifact_id: req.artifact_id,
            artifact_title,
            status: "queued".to_string(),
        },
        system_context,
    })
}

pub async fn start_ab_run(
    db: Arc<Mutex<Connection>>,
    provider: Arc<dyn ArenaProvider>,
    req: &StartContextAbRequest,
) -> std::result::Result<StartContextAbResponse, AbRunError> {
    let created = {
        let conn = db.lock().unwrap();
        create_ab_run(&conn, req)?
    };
    spawn_created_run(
        db.clone(),
        provider.clone(),
        created.response.baseline_run_id,
        None,
        CancellationToken::new(),
        req.allow_local_exec,
        "patch".to_string(),
        8,
        true,
    );
    spawn_created_run(
        db,
        provider,
        created.response.optimized_run_id,
        Some(created.system_context),
        CancellationToken::new(),
        req.allow_local_exec,
        "patch".to_string(),
        8,
        true,
    );
    Ok(created.response)
}

#[cfg(test)]
pub async fn run_ab_comparison(
    db: Arc<Mutex<Connection>>,
    provider: Arc<dyn ArenaProvider>,
    req: &StartContextAbRequest,
) -> std::result::Result<ContextAbRunDetail, AbRunError> {
    let created = {
        let conn = db.lock().unwrap();
        create_ab_run(&conn, req)?
    };
    execute_run_with_options(
        db.clone(),
        provider.clone(),
        created.response.baseline_run_id,
        None,
        CancellationToken::new(),
        req.allow_local_exec,
        "patch",
        8,
        true,
    )
    .await
    .map_err(AbRunError::Internal)?;
    execute_run_with_options(
        db.clone(),
        provider,
        created.response.optimized_run_id,
        Some(created.system_context),
        CancellationToken::new(),
        req.allow_local_exec,
        "patch",
        8,
        true,
    )
    .await
    .map_err(AbRunError::Internal)?;
    let conn = db.lock().unwrap();
    get_ab_run_detail(&conn, created.response.id)
        .map_err(AbRunError::Internal)?
        .ok_or_else(|| AbRunError::Internal(anyhow!("arena ab run not found after execution")))
}

fn row_to_ab_meta(row: &rusqlite::Row<'_>) -> rusqlite::Result<AbRowMeta> {
    Ok(AbRowMeta {
        id: row.get(0)?,
        benchmark_id: row.get(1)?,
        benchmark_name: row.get(2)?,
        baseline_run_id: row.get(3)?,
        optimized_run_id: row.get(4)?,
        artifact_id: row.get(5)?,
        artifact_title: row.get(6)?,
        context_preview: row.get(7)?,
        created_at: row.get(8)?,
    })
}

pub fn list_ab_runs(conn: &Connection) -> Result<Vec<ContextAbRunSummary>> {
    apply_ab_migration(conn)?;
    ensure_arena_identity_columns(conn)?;
    let mut stmt = conn.prepare(
        "SELECT ab.id, ab.benchmark_id, b.name, ab.baseline_run_id, ab.optimized_run_id,
                ab.artifact_id, ab.artifact_title, ab.context_preview, ab.created_at
         FROM arena_ab_runs ab
         LEFT JOIN benchmarks b ON b.id = ab.benchmark_id
         ORDER BY ab.created_at DESC, ab.id DESC",
    )?;
    let metas = stmt
        .query_map([], row_to_ab_meta)?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let mut summaries = Vec::with_capacity(metas.len());
    for meta in metas {
        let Some(baseline_run) = get_run(conn, meta.baseline_run_id)? else {
            continue;
        };
        let Some(optimized_run) = get_run(conn, meta.optimized_run_id)? else {
            continue;
        };
        let baseline_results = load_run_results(conn, meta.baseline_run_id)?;
        let optimized_results = load_run_results(conn, meta.optimized_run_id)?;
        let base_stats =
            summarize_side(baseline_results.iter(), baseline_run.total_requests.max(0));
        let opt_stats = summarize_side(
            optimized_results.iter(),
            optimized_run.total_requests.max(0),
        );
        let status = combined_ab_status(&baseline_run.status, &optimized_run.status);
        let models = ordered_ab_models(&baseline_run, &optimized_run);
        summaries.push(ContextAbRunSummary {
            id: meta.id,
            benchmark_id: meta.benchmark_id,
            benchmark_name: meta.benchmark_name,
            baseline_run_id: meta.baseline_run_id,
            optimized_run_id: meta.optimized_run_id,
            artifact_id: meta.artifact_id,
            artifact_title: meta.artifact_title,
            context_preview: meta.context_preview,
            status,
            models,
            baseline_pass_rate: base_stats.pass_rate,
            optimized_pass_rate: opt_stats.pass_rate,
            pass_rate_delta: opt_stats.pass_rate - base_stats.pass_rate,
            baseline_median_latency_ms: base_stats.median_latency_ms,
            optimized_median_latency_ms: opt_stats.median_latency_ms,
            latency_delta_ms: delta_opt(base_stats.median_latency_ms, opt_stats.median_latency_ms),
            baseline_cost_usd: base_stats.cost_usd,
            optimized_cost_usd: opt_stats.cost_usd,
            cost_delta_usd: opt_stats.cost_usd - base_stats.cost_usd,
            created_at: meta.created_at,
        });
    }
    Ok(summaries)
}

pub fn get_ab_run_detail(conn: &Connection, ab_id: i64) -> Result<Option<ContextAbRunDetail>> {
    apply_ab_migration(conn)?;
    ensure_arena_identity_columns(conn)?;
    let meta: Option<AbRowMeta> = conn
        .query_row(
            "SELECT ab.id, ab.benchmark_id, b.name, ab.baseline_run_id, ab.optimized_run_id,
                    ab.artifact_id, ab.artifact_title, ab.context_preview, ab.created_at
             FROM arena_ab_runs ab
             LEFT JOIN benchmarks b ON b.id = ab.benchmark_id
             WHERE ab.id = ?1",
            params![ab_id],
            row_to_ab_meta,
        )
        .optional()?;
    let Some(meta) = meta else {
        return Ok(None);
    };
    let Some(baseline_run) = get_run(conn, meta.baseline_run_id)? else {
        return Ok(None);
    };
    let Some(optimized_run) = get_run(conn, meta.optimized_run_id)? else {
        return Ok(None);
    };
    let baseline_results = load_run_results(conn, meta.baseline_run_id)?;
    let optimized_results = load_run_results(conn, meta.optimized_run_id)?;
    let baseline_refs: Vec<&ArenaResultRow> = baseline_results.iter().collect();
    let optimized_refs: Vec<&ArenaResultRow> = optimized_results.iter().collect();
    let base_overall = summarize_side(
        baseline_refs.iter().copied(),
        baseline_run.total_requests.max(0),
    );
    let opt_overall = summarize_side(
        optimized_refs.iter().copied(),
        optimized_run.total_requests.max(0),
    );

    let mut task_stmt = conn.prepare(
        "SELECT id, title, category, difficulty FROM benchmark_tasks WHERE benchmark_id = ?1 ORDER BY id ASC",
    )?;
    let tasks = task_stmt
        .query_map(params![meta.benchmark_id], |r| {
            Ok(ArenaTaskInfo {
                id: r.get(0)?,
                title: r.get(1)?,
                category: r.get(2)?,
                difficulty: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;

    let model_names = ordered_ab_models(&baseline_run, &optimized_run);
    let mut models = Vec::with_capacity(model_names.len());
    for model in &model_names {
        let b_model: Vec<&ArenaResultRow> = baseline_refs
            .iter()
            .copied()
            .filter(|r| r.model == *model)
            .collect();
        let o_model: Vec<&ArenaResultRow> = optimized_refs
            .iter()
            .copied()
            .filter(|r| r.model == *model)
            .collect();
        let b_stats = summarize_side(
            b_model.iter().copied(),
            scheduled_for_model(&baseline_run, model),
        );
        let o_stats = summarize_side(
            o_model.iter().copied(),
            scheduled_for_model(&optimized_run, model),
        );
        let (
            matched_evaluated_tasks,
            paired_baseline_pass_rate,
            paired_optimized_pass_rate,
            paired_pass_rate_delta,
        ) = paired_metrics(&b_model, &o_model, |r| r.task_id);
        let flags = comparison_flags(
            &baseline_run,
            &optimized_run,
            &b_stats,
            &o_stats,
            matched_evaluated_tasks,
        );
        let context_overhead_input_tokens =
            paired_context_overhead_input_tokens(&b_model, &o_model, |r| r.task_id);
        models.push(AbModelComparison {
            model: model.clone(),
            baseline_attempts: b_stats.attempts,
            baseline_passed: b_stats.passed,
            optimized_attempts: o_stats.attempts,
            optimized_passed: o_stats.passed,
            baseline_pass_rate: b_stats.pass_rate,
            optimized_pass_rate: o_stats.pass_rate,
            pass_rate_delta: o_stats.pass_rate - b_stats.pass_rate,
            baseline_median_latency_ms: b_stats.median_latency_ms,
            optimized_median_latency_ms: o_stats.median_latency_ms,
            latency_delta_ms: delta_opt(b_stats.median_latency_ms, o_stats.median_latency_ms),
            baseline_cost_usd: b_stats.cost_usd,
            optimized_cost_usd: o_stats.cost_usd,
            cost_delta_usd: o_stats.cost_usd - b_stats.cost_usd,
            baseline_completed_responses: b_stats.completed_responses,
            baseline_failed: b_stats.failed,
            baseline_errors: b_stats.errors,
            baseline_skipped: b_stats.skipped,
            baseline_evaluation_coverage: b_stats.evaluation_coverage,
            baseline_evaluated_pass_rate: b_stats.evaluated_pass_rate,
            optimized_completed_responses: o_stats.completed_responses,
            optimized_failed: o_stats.failed,
            optimized_errors: o_stats.errors,
            optimized_skipped: o_stats.skipped,
            optimized_evaluation_coverage: o_stats.evaluation_coverage,
            optimized_evaluated_pass_rate: o_stats.evaluated_pass_rate,
            matched_evaluated_tasks,
            paired_baseline_pass_rate,
            paired_optimized_pass_rate,
            paired_pass_rate_delta,
            comparison_conclusive: flags.comparison_conclusive,
            cost_comparison_valid: flags.cost_comparison_valid,
            inconclusive_reason: flags.inconclusive_reason,
            integrity: flags.integrity.clone(),
            quality_comparison_valid: flags.quality_comparison_valid,
            evaluation_caveats: flags.caveats.clone(),
            baseline_provider_reliability: provider_reliability(&b_stats),
            optimized_provider_reliability: provider_reliability(&o_stats),
            baseline_truncation_count: b_stats.truncation_count,
            baseline_truncation_rate: truncation_rate(&b_stats),
            optimized_truncation_count: o_stats.truncation_count,
            optimized_truncation_rate: truncation_rate(&o_stats),
            context_overhead_input_tokens,
        });
    }

    let mut matrix = Vec::with_capacity(tasks.len() * model_names.len());
    for task in &tasks {
        for model in &model_names {
            let b_stats = summarize_side(
                baseline_results
                    .iter()
                    .filter(|r| r.task_id == task.id && r.model == *model),
                0,
            );
            let o_stats = summarize_side(
                optimized_results
                    .iter()
                    .filter(|r| r.task_id == task.id && r.model == *model),
                0,
            );
            let pass_rate_delta = o_stats.pass_rate - b_stats.pass_rate;
            let outcome = if b_stats.attempts == 0 || o_stats.attempts == 0 {
                "pending"
            } else if (b_stats.errors > 0 && b_stats.completed_responses == 0)
                || (o_stats.errors > 0 && o_stats.completed_responses == 0)
            {
                "error"
            } else if pass_rate_delta > 1e-9 {
                "improved"
            } else if pass_rate_delta < -1e-9 {
                "regressed"
            } else if o_stats.pass_rate > 0.0 {
                "unchanged_pass"
            } else {
                "unchanged_fail"
            };
            matrix.push(AbTaskComparisonCell {
                task_id: task.id,
                task_title: task.title.clone(),
                category: task.category.clone(),
                difficulty: task.difficulty.clone(),
                model: model.clone(),
                baseline_attempts: b_stats.attempts,
                baseline_passed: b_stats.passed,
                baseline_failed: b_stats.failed,
                baseline_errors: b_stats.errors,
                baseline_pass_rate: b_stats.pass_rate,
                baseline_latest_status: b_stats.latest_status,
                baseline_median_latency_ms: b_stats.median_latency_ms,
                baseline_cost_usd: b_stats.cost_usd,
                optimized_attempts: o_stats.attempts,
                optimized_passed: o_stats.passed,
                optimized_failed: o_stats.failed,
                optimized_errors: o_stats.errors,
                optimized_pass_rate: o_stats.pass_rate,
                optimized_latest_status: o_stats.latest_status,
                optimized_median_latency_ms: o_stats.median_latency_ms,
                optimized_cost_usd: o_stats.cost_usd,
                pass_rate_delta,
                latency_delta_ms: delta_opt(b_stats.median_latency_ms, o_stats.median_latency_ms),
                cost_delta_usd: o_stats.cost_usd - b_stats.cost_usd,
                outcome: outcome.to_string(),
            });
        }
    }

    let (
        matched_evaluated_tasks,
        paired_baseline_pass_rate,
        paired_optimized_pass_rate,
        paired_pass_rate_delta,
    ) = paired_metrics(&baseline_refs, &optimized_refs, |r| {
        (r.task_id, r.model.clone())
    });
    let overall_flags = comparison_flags(
        &baseline_run,
        &optimized_run,
        &base_overall,
        &opt_overall,
        matched_evaluated_tasks,
    );
    let status = combined_ab_status(&baseline_run.status, &optimized_run.status);
    Ok(Some(ContextAbRunDetail {
        id: meta.id,
        benchmark_id: meta.benchmark_id,
        benchmark_name: meta.benchmark_name,
        artifact_id: meta.artifact_id,
        artifact_title: meta.artifact_title,
        context_preview: meta.context_preview,
        status,
        created_at: meta.created_at,
        baseline_run,
        optimized_run,
        baseline_pass_rate: base_overall.pass_rate,
        optimized_pass_rate: opt_overall.pass_rate,
        pass_rate_delta: opt_overall.pass_rate - base_overall.pass_rate,
        baseline_cost_usd: base_overall.cost_usd,
        optimized_cost_usd: opt_overall.cost_usd,
        cost_delta_usd: opt_overall.cost_usd - base_overall.cost_usd,
        baseline_completed_responses: base_overall.completed_responses,
        baseline_failed: base_overall.failed,
        baseline_errors: base_overall.errors,
        baseline_skipped: base_overall.skipped,
        baseline_evaluation_coverage: base_overall.evaluation_coverage,
        baseline_evaluated_pass_rate: base_overall.evaluated_pass_rate,
        optimized_completed_responses: opt_overall.completed_responses,
        optimized_failed: opt_overall.failed,
        optimized_errors: opt_overall.errors,
        optimized_skipped: opt_overall.skipped,
        optimized_evaluation_coverage: opt_overall.evaluation_coverage,
        optimized_evaluated_pass_rate: opt_overall.evaluated_pass_rate,
        matched_evaluated_tasks,
        paired_baseline_pass_rate,
        paired_optimized_pass_rate,
        paired_pass_rate_delta,
        comparison_conclusive: overall_flags.comparison_conclusive,
        cost_comparison_valid: overall_flags.cost_comparison_valid,
        inconclusive_reason: overall_flags.inconclusive_reason,
        integrity: overall_flags.integrity,
        quality_comparison_valid: overall_flags.quality_comparison_valid,
        evaluation_caveats: overall_flags.caveats,
        models,
        tasks,
        matrix,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::benchmarks::builder::{create_benchmark, insert_task};
    use crate::benchmarks::schema::{NewBenchmark, NewBenchmarkTask};

    fn test_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../migrations/001_initial.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../../migrations/007_benchmarks_arena.sql"))
            .unwrap();
        conn
    }

    fn benchmark_with_tasks(conn: &Connection) -> i64 {
        let id = create_benchmark(
            conn,
            &NewBenchmark {
                name: "Arena test".to_string(),
                description: None,
                version: Some("1".to_string()),
                origin: Some("synthetic".to_string()),
                language: Some("Python".to_string()),
            },
        )
        .unwrap();
        for (title, prompt, expected) in
            [("Task one", "Return 1", "1"), ("Task two", "Return 2", "2")]
        {
            insert_task(
                conn,
                id,
                &NewBenchmarkTask {
                    title: title.to_string(),
                    category: Some("feature_dev".to_string()),
                    difficulty: Some("easy".to_string()),
                    origin: Some("synthetic".to_string()),
                    source_session_id: None,
                    prompt: prompt.to_string(),
                    starter_code: Some("return 0".to_string()),
                    constraints_json: Some("[]".to_string()),
                    verification_type: "exact_match".to_string(),
                    verification_spec_json: format!(r#"{{"expected":"{expected}"}}"#),
                    reference_solution: Some(expected.to_string()),
                    validation_status: Some("validated".to_string()),
                    validation_report_json: Some("{}".to_string()),
                },
            )
            .unwrap();
        }
        id
    }

    #[tokio::test]
    async fn concurrent_runner_persists_live_results_and_matrix() {
        let db = Arc::new(Mutex::new(test_db()));
        let benchmark_id = {
            let conn = db.lock().unwrap();
            benchmark_with_tasks(&conn)
        };
        let provider = Arc::new(
            MockArenaProvider::new()
                .with_model_default("model-a", "1")
                .with_model_default("model-b", "wrong")
                .with_delay(10),
        );
        let provider_trait: Arc<dyn ArenaProvider> = provider.clone();
        let detail = run_arena(
            db.clone(),
            provider_trait,
            StartArenaRequest {
                benchmark_id,
                models: vec!["model-a".to_string(), "model-b".to_string()],
                attempts_per_task: Some(1),
                concurrency: Some(2),
                max_output_tokens: Some(128),
                spend_limit_usd: None,
                allow_local_exec: false,
                execution_mode: None,
                max_turns: None,
                allow_draft_experimental: false,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(detail.run.status, "completed");
        assert_eq!(detail.run.total_requests, 4);
        assert_eq!(detail.run.completed_requests, 4);
        assert_eq!(detail.results.len(), 4);
        assert_eq!(detail.matrix.len(), 4);
        assert_eq!(provider.calls(), 4);
        let model_a_passes = detail
            .results
            .iter()
            .filter(|r| r.model == "model-a" && r.status == "passed")
            .count();
        let model_b_fails = detail
            .results
            .iter()
            .filter(|r| r.model == "model-b" && r.status == "failed")
            .count();
        assert_eq!(model_a_passes, 1);
        assert_eq!(model_b_fails, 2);
        assert_eq!(detail.progress_percent, 100.0);
    }

    #[tokio::test]
    async fn unknown_model_pricing_skips_only_that_model_under_spend_limit() {
        let db = Arc::new(Mutex::new(test_db()));
        let benchmark_id = {
            let conn = db.lock().unwrap();
            benchmark_with_tasks(&conn)
        };
        // Default mock cost is 0.0, which used to look like "free" even for an
        // unpriced model name.
        let provider = Arc::new(
            MockArenaProvider::new()
                .with_model_default("mystery-model-xyz", "1")
                .with_model_default("model-a", "1")
                .with_cost_per_request(0.0),
        );
        let provider_trait: Arc<dyn ArenaProvider> = provider.clone();
        let detail = run_arena(
            db,
            provider_trait,
            StartArenaRequest {
                benchmark_id,
                models: vec!["mystery-model-xyz".to_string()],
                attempts_per_task: Some(1),
                concurrency: Some(1),
                max_output_tokens: Some(64),
                spend_limit_usd: Some(1.0),
                allow_local_exec: false,
                execution_mode: None,
                max_turns: None,
                allow_draft_experimental: false,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(provider.calls(), 0);
        assert_eq!(detail.run.status, "provider_failure");
        assert_eq!(detail.run.completed_requests, 2);
        assert!(detail.results.iter().all(|r| r.status == "error"));
        let blocked = detail
            .results
            .iter()
            .find(|r| {
                r.error_message.as_deref()
                    == Some("skipped: model pricing unknown under spend limit")
            })
            .expect("unpriced model job must record a clear skip error");
        assert_eq!(blocked.status, "error");
    }

    #[tokio::test]
    async fn unpriced_model_does_not_abort_priced_models_in_same_run() {
        struct MixedCostProvider;
        impl ArenaProvider for MixedCostProvider {
            fn name(&self) -> &'static str {
                "mixed"
            }
            fn estimate_cost_usd(&self, request: &ArenaRequest) -> Option<f64> {
                if request.model == "model-a" {
                    Some(0.01)
                } else {
                    Some(0.0)
                }
            }
            fn generate<'a>(
                &'a self,
                request: ArenaRequest,
                _cancel: &'a CancellationToken,
            ) -> BoxFuture<'a, Result<ArenaResponse>> {
                Box::pin(async move {
                    let answer = if request.prompt.contains("Return 2") {
                        "2"
                    } else {
                        "1"
                    };
                    Ok(ArenaResponse {
                        response_text: answer.to_string(),
                        input_tokens: 10,
                        output_tokens: 10,
                        latency_ms: 5,
                        cost_usd: Some(0.01),
                        model: request.model,
                    })
                })
            }
        }
        let db = Arc::new(Mutex::new(test_db()));
        let benchmark_id = {
            let conn = db.lock().unwrap();
            benchmark_with_tasks(&conn)
        };
        // model-a is priced; mystery-model-xyz reports $0 without static pricing.
        let provider_trait: Arc<dyn ArenaProvider> = Arc::new(MixedCostProvider);
        let detail = run_arena(
            db,
            provider_trait,
            StartArenaRequest {
                benchmark_id,
                models: vec!["model-a".to_string(), "mystery-model-xyz".to_string()],
                attempts_per_task: Some(1),
                concurrency: Some(1),
                max_output_tokens: Some(64),
                spend_limit_usd: Some(1.0),
                allow_local_exec: false,
                execution_mode: None,
                max_turns: None,
                allow_draft_experimental: false,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(detail.run.status, "partially_completed");
        let model_a_results: Vec<_> = detail
            .results
            .iter()
            .filter(|r| r.model == "model-a")
            .collect();
        assert_eq!(model_a_results.len(), 2);
        assert!(model_a_results.iter().all(|r| r.status == "passed"));
        let skipped_results: Vec<_> = detail
            .results
            .iter()
            .filter(|r| r.model == "mystery-model-xyz")
            .collect();
        assert_eq!(skipped_results.len(), 2);
        assert!(skipped_results.iter().all(|r| {
            r.status == "error"
                && r.error_message.as_deref()
                    == Some("skipped: model pricing unknown under spend limit")
        }));
    }

    #[test]
    fn prompt_requests_python_code_only_matches_python_exec_tasks() {
        let json_task_with_python_snippet = "Normalize the CSV into deterministic JSON.\n\nStarter code:\n```python\ndef normalize_csv(csv_text):\n    return {\"rows\": []}\n```\n\nReturn only a JSON object with keys rows, duplicate_ids, dropped_count.";
        assert!(!prompt_requests_python_code(json_task_with_python_snippet));

        let python_exec_task = BenchmarkTaskFull {
            id: 0,
            benchmark_id: 0,
            title: "Python exec".to_string(),
            category: None,
            difficulty: None,
            origin: "synthetic".to_string(),
            source_session_id: None,
            prompt: "Implement solution.py so the tests pass.".to_string(),
            starter_code: None,
            constraints_json: "[]".to_string(),
            verification_type: "python_exec".to_string(),
            verification_spec_json: "{}".to_string(),
            reference_solution: None,
            validation_status: "validated".to_string(),
            validation_report_json: "{}".to_string(),
            created_at: now_rfc3339(),
        };
        let composed = compose_prompt(&python_exec_task);
        assert!(prompt_requests_python_code(&composed));
    }

    #[tokio::test]
    async fn spend_limit_stops_scheduling_new_requests() {
        let db = Arc::new(Mutex::new(test_db()));
        let benchmark_id = {
            let conn = db.lock().unwrap();
            benchmark_with_tasks(&conn)
        };
        let provider = Arc::new(
            MockArenaProvider::new()
                .with_model_default("model-a", "1")
                .with_cost_per_request(0.10),
        );
        let provider_trait: Arc<dyn ArenaProvider> = provider.clone();
        let detail = run_arena(
            db,
            provider_trait,
            StartArenaRequest {
                benchmark_id,
                models: vec!["model-a".to_string()],
                attempts_per_task: Some(1),
                concurrency: Some(1),
                max_output_tokens: Some(64),
                spend_limit_usd: Some(0.15),
                allow_local_exec: false,
                execution_mode: None,
                max_turns: None,
                allow_draft_experimental: false,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(detail.run.status, "budget_exhausted");
        assert_eq!(detail.run.total_requests, 2);
        assert_eq!(detail.run.completed_requests, 1);
        assert_eq!(provider.calls(), 1);
        assert!((detail.run.estimated_cost_usd - 0.10).abs() < 1e-9);
    }

    #[tokio::test]
    async fn cancellation_stops_active_run() {
        let db = Arc::new(Mutex::new(test_db()));
        let benchmark_id = {
            let conn = db.lock().unwrap();
            benchmark_with_tasks(&conn)
        };
        let provider = Arc::new(
            MockArenaProvider::new()
                .with_model_default("model-a", "1")
                .with_delay(300),
        );
        let provider_trait: Arc<dyn ArenaProvider> = provider.clone();
        let token = CancellationToken::new();
        let token_clone = token.clone();
        let db_clone = db.clone();
        let handle = tokio::spawn(async move {
            run_arena(
                db_clone,
                provider_trait,
                StartArenaRequest {
                    benchmark_id,
                    models: vec!["model-a".to_string()],
                    attempts_per_task: Some(1),
                    concurrency: Some(1),
                    max_output_tokens: Some(64),
                    spend_limit_usd: None,
                    allow_local_exec: false,
                    execution_mode: None,
                    max_turns: None,
                    allow_draft_experimental: false,
                },
                token_clone,
            )
            .await
        });
        tokio::time::sleep(std::time::Duration::from_millis(60)).await;
        token.cancel();
        let detail = tokio::time::timeout(std::time::Duration::from_secs(3), handle)
            .await
            .expect("cancellation should finish promptly")
            .unwrap()
            .unwrap();
        assert_eq!(detail.run.status, "cancelled");
        assert!(detail.run.completed_requests < detail.run.total_requests);
        assert!(provider.calls() <= 2);
    }

    #[tokio::test]
    async fn provider_error_is_recorded_as_error_row() {
        let db = Arc::new(Mutex::new(test_db()));
        let benchmark_id = {
            let conn = db.lock().unwrap();
            benchmark_with_tasks(&conn)
        };
        let provider = Arc::new(MockArenaProvider::new().with_fail_model("bad-model"));
        let provider_trait: Arc<dyn ArenaProvider> = provider.clone();
        let detail = run_arena(
            db,
            provider_trait,
            StartArenaRequest {
                benchmark_id,
                models: vec!["bad-model".to_string()],
                attempts_per_task: Some(1),
                concurrency: Some(1),
                max_output_tokens: Some(64),
                spend_limit_usd: None,
                allow_local_exec: false,
                execution_mode: None,
                max_turns: None,
                allow_draft_experimental: false,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(detail.results.len(), 2);
        assert!(detail.results.iter().all(|r| r.status == "error"));
        assert!(detail.results.iter().all(|r| r.error_message.is_some()));
        // All jobs errored due to provider errors: explicit terminal status.
        assert_eq!(detail.run.status, "provider_failure");
    }

    #[test]
    fn validated_only_gate_blocks_draft_tasks_unless_opted_in() {
        let conn = test_db();
        let benchmark_id = create_benchmark(
            &conn,
            &NewBenchmark {
                name: "Validation gate".to_string(),
                description: None,
                version: Some("1".to_string()),
                origin: Some("synthetic".to_string()),
                language: Some("Python".to_string()),
            },
        )
        .unwrap();
        let insert = |title: &str, status: Option<&str>| {
            insert_task(
                &conn,
                benchmark_id,
                &NewBenchmarkTask {
                    title: title.to_string(),
                    category: Some("feature_dev".to_string()),
                    difficulty: Some("easy".to_string()),
                    origin: Some("synthetic".to_string()),
                    source_session_id: None,
                    prompt: "Return 1".to_string(),
                    starter_code: Some("return 0".to_string()),
                    constraints_json: Some("[]".to_string()),
                    verification_type: "exact_match".to_string(),
                    verification_spec_json: r#"{"expected":"1"}"#.to_string(),
                    reference_solution: Some("1".to_string()),
                    validation_status: status.map(str::to_string),
                    validation_report_json: Some("{}".to_string()),
                },
            )
            .unwrap()
        };
        insert("Draft task", Some("draft"));
        insert("Failed task", Some("failed_validation"));

        let base_req = |allow_draft: bool| StartArenaRequest {
            benchmark_id,
            models: vec!["model-a".to_string()],
            attempts_per_task: Some(1),
            concurrency: Some(1),
            max_output_tokens: Some(64),
            spend_limit_usd: None,
            allow_local_exec: false,
            execution_mode: None,
            max_turns: None,
            allow_draft_experimental: allow_draft,
        };

        // Default: no validated tasks -> clear 400 error from start_arena_run.
        let err = create_run(&conn, &base_req(false)).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("no validated tasks"), "{msg}");
        assert!(msg.contains("draft or failed_validation"), "{msg}");

        // Explicit opt-in flag allows the experimental draft tasks.
        let run_id = create_run(&conn, &base_req(true)).unwrap();
        let total: i64 = conn
            .query_row(
                "SELECT total_requests FROM arena_runs WHERE id = ?1",
                params![run_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(total, 2);

        // Mixed benchmark: only the validated task is scheduled by default.
        insert("Validated task", Some("validated"));
        let filtered_run = create_run(&conn, &base_req(false)).unwrap();
        let filtered_total: i64 = conn
            .query_row(
                "SELECT total_requests FROM arena_runs WHERE id = ?1",
                params![filtered_run],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(filtered_total, 1);
    }

    fn test_db_with_ab() -> Connection {
        let conn = test_db();
        conn.execute_batch(include_str!("../../migrations/006_optimizer_artifacts.sql"))
            .unwrap();
        crate::benchmarks::apply_ab_migration(&conn).unwrap();
        conn
    }

    /// A router names the model it chose and what the request cost.
    #[tokio::test]
    async fn fireworks_cost_and_routed_model_come_from_the_response() {
        use axum::{routing::post, Json, Router};
        let reply = json!({
            "model": "routed-model",
            "choices": [{"finish_reason": "stop", "message": {"content": "{\"response\":\"ok\"}"}}],
            "usage": {"prompt_tokens": 1000, "completion_tokens": 10, "cost": 0.0123}
        });
        let app = Router::new().route(
            "/chat/completions",
            post(move || std::future::ready(Json(reply.clone()))),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut client = FireworksClient::from_env();
        client.api_key = Some("test".to_string());
        client.base_url = format!("http://{address}");
        let request = ArenaRequest {
            task_id: 1,
            model: "auto".to_string(),
            prompt: "Say ok".to_string(),
            system_context: None,
            max_output_tokens: 100,
            task_key: "t".to_string(),
        };
        let provider = FireworksArenaProvider::new(client);
        let response = provider
            .generate(request, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(response.response_text, "ok");
        assert_eq!(response.model, "routed-model");
        assert_eq!(response.cost_usd, Some(0.0123));
    }

    /// Code is streamed as plain text, and a cut-off answer keeps its cost.
    #[tokio::test]
    async fn python_answers_are_streamed_and_cut_off_answers_are_paid_for() {
        use axum::{routing::post, Router};
        async fn ask(end: &'static str) -> Result<ArenaResponse> {
            let body = [
                r#"data: {"model":"routed","choices":[{"delta":{"content":"```python\nx = "}}]}"#,
                r#"data: {"model":"routed","choices":[{"delta":{"content":"1\n```"}}]}"#,
                end,
                r#"data: {"model":"routed","choices":[],"usage":{"prompt_tokens":7,"completion_tokens":9,"cost":0.5}}"#,
                "data: [DONE]",
                "",
            ]
            .join("\n\n");
            let app = Router::new().route(
                "/chat/completions",
                post(move || std::future::ready(body.clone())),
            );
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let mut client = FireworksClient::from_env();
            client.api_key = Some("test".to_string());
            client.base_url = format!("http://{address}");
            let request = ArenaRequest {
                task_id: 1,
                model: "auto".to_string(),
                prompt: "Return ONLY the complete Python source code".to_string(),
                system_context: None,
                max_output_tokens: 100,
                task_key: "t".to_string(),
            };
            FireworksArenaProvider::new(client)
                .generate(request, &CancellationToken::new())
                .await
        }
        let done = ask(r#"data: {"choices":[{"delta":{},"finish_reason":"stop"}]}"#)
            .await
            .unwrap();
        assert_eq!(done.response_text, "```python\nx = 1\n```");
        assert_eq!((done.model.as_str(), done.cost_usd), ("routed", Some(0.5)));
        let cut = ask(r#"data: {"choices":[{"delta":{},"finish_reason":"length"}]}"#)
            .await
            .unwrap_err();
        let cut = cut
            .downcast_ref::<crate::inference::TruncatedAnswer>()
            .unwrap();
        assert_eq!((cut.completion_tokens, cut.cost_usd), (9, Some(0.5)));
    }

    #[test]
    fn arena_response_extraction_handles_wrapped_and_direct_agentic_actions() {
        let wrapped = r#"{"response":"{\"action\":\"list_files\",\"path\":\".\"}"}"#;
        assert_eq!(
            extract_arena_response_text(wrapped, true).unwrap(),
            r#"{"action":"list_files","path":"."}"#
        );
        let direct = r#"{"action":"read_file","path":"calc.py"}"#;
        assert_eq!(extract_arena_response_text(direct, true).unwrap(), direct);
        assert!(extract_arena_response_text(direct, false).is_err());
        let fenced = "```json\n{\"response\":\"{\\\"action\\\":\\\"finish\\\"}\"}\n```";
        assert_eq!(
            extract_arena_response_text(fenced, true).unwrap(),
            r#"{"action":"finish"}"#
        );
        let fenced_diff = "```diff\n--- a/x\n+++ b/x\n```";
        assert_eq!(
            extract_arena_response_text(fenced_diff, false).unwrap(),
            "--- a/x\n+++ b/x"
        );
        assert_eq!(
            extract_arena_response_text("plain answer", false).unwrap(),
            "plain answer"
        );
    }

    #[test]
    fn context_ab_migration_is_idempotent() {
        let conn = test_db();
        crate::benchmarks::apply_ab_migration(&conn).unwrap();
        crate::benchmarks::apply_ab_migration(&conn).unwrap();
        let table_exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='arena_ab_runs'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(table_exists, 1);

        // Ensure arena_results UNIQUE(run_id, task_id, model, attempt) constraint remains intact.
        let benchmark_id = benchmark_with_tasks(&conn);
        let run_id = create_run(
            &conn,
            &StartArenaRequest {
                benchmark_id,
                models: vec!["m".to_string()],
                attempts_per_task: Some(1),
                concurrency: Some(1),
                max_output_tokens: Some(64),
                spend_limit_usd: None,
                allow_local_exec: false,
                execution_mode: None,
                max_turns: None,
                allow_draft_experimental: false,
            },
        )
        .unwrap();
        let task_id: i64 = conn
            .query_row(
                "SELECT id FROM benchmark_tasks WHERE benchmark_id = ?1 LIMIT 1",
                params![benchmark_id],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO arena_results (run_id, task_id, model, attempt, status, verifier_output_json, created_at)
             VALUES (?1, ?2, 'm', 1, 'passed', '{}', '2026-01-01T00:00:00Z')",
            params![run_id, task_id],
        )
        .unwrap();
        let dup = conn.execute(
            "INSERT INTO arena_results (run_id, task_id, model, attempt, status, verifier_output_json, created_at)
             VALUES (?1, ?2, 'm', 1, 'failed', '{}', '2026-01-01T00:00:01Z')",
            params![run_id, task_id],
        );
        assert!(dup.is_err());
    }

    #[tokio::test]
    async fn context_ab_comparison_persists_runs_and_computes_deltas() {
        let db = Arc::new(Mutex::new(test_db_with_ab()));
        let (benchmark_id, task_one_prompt, task_two_prompt) = {
            let conn = db.lock().unwrap();
            let bid = benchmark_with_tasks(&conn);
            let tasks = get_full_tasks(&conn, bid).unwrap();
            let p1 = compose_prompt(&tasks[0]);
            let p2 = compose_prompt(&tasks[1]);
            conn.execute(
                "INSERT INTO generated_artifacts (
                    id, artifact_type, target_path, title, content, created_at
                 ) VALUES (42, 'claude_md', 'CLAUDE.md', 'CLAUDE.md Optimization',
                           'Always output exact numbers without extra prose.', '2026-01-01T00:00:00Z')",
                [],
            )
            .unwrap();
            (bid, p1, p2)
        };

        let provider = Arc::new(
            MockArenaProvider::new()
                // Baseline: model-a gets 1/2 (0.5), model-b gets 0/2 (0.0)
                .with_model_default("model-a", "1")
                .with_model_default("model-b", "wrong")
                .with_delay(10)
                .with_cost_per_request(0.02)
                // With context: model-a gets 2/2 (1.0), model-b gets 1/2 (0.5)
                .with_context_answer("model-a", &task_one_prompt, "1")
                .with_context_answer("model-a", &task_two_prompt, "2")
                .with_context_answer("model-b", &task_one_prompt, "1")
                .with_context_answer("model-b", &task_two_prompt, "wrong")
                .with_context_delay(25)
                .with_context_cost_per_request(0.03),
        );
        let provider_trait: Arc<dyn ArenaProvider> = provider.clone();

        let detail = run_ab_comparison(
            db.clone(),
            provider_trait,
            &StartContextAbRequest {
                benchmark_id,
                models: vec!["model-a".to_string(), "model-b".to_string()],
                artifact_id: Some(42),
                optimized_context: None,
                context_label: None,
                attempts_per_task: Some(1),
                concurrency: Some(2),
                max_output_tokens: Some(128),
                spend_limit_usd: Some(2.0),
                allow_local_exec: false,
            },
        )
        .await
        .unwrap();

        assert_eq!(detail.status, "completed");
        assert_eq!(detail.artifact_id, Some(42));
        assert_eq!(
            detail.artifact_title.as_deref(),
            Some("CLAUDE.md Optimization")
        );
        assert_eq!(detail.baseline_run.spend_limit_usd, Some(1.0));
        assert_eq!(detail.optimized_run.spend_limit_usd, Some(1.0));

        // Verify baseline requests had no system_context and optimized requests received the artifact content.
        let recorded = provider.recorded_requests();
        assert_eq!(recorded.len(), 8);
        assert_eq!(
            recorded
                .iter()
                .filter(|r| r.system_context.is_none())
                .count(),
            4
        );
        assert_eq!(
            recorded
                .iter()
                .filter(|r| r.system_context.as_deref()
                    == Some("Always output exact numbers without extra prose."))
                .count(),
            4
        );

        // Overall deltas: baseline = 1/4 (0.25), optimized = 3/4 (0.75)
        assert!((detail.baseline_pass_rate - 0.25).abs() < 1e-9);
        assert!((detail.optimized_pass_rate - 0.75).abs() < 1e-9);
        assert!((detail.pass_rate_delta - 0.50).abs() < 1e-9);
        assert!((detail.baseline_cost_usd - 0.08).abs() < 1e-9);
        assert!((detail.optimized_cost_usd - 0.12).abs() < 1e-9);
        assert!((detail.cost_delta_usd - 0.04).abs() < 1e-9);

        let model_a = detail.models.iter().find(|m| m.model == "model-a").unwrap();
        assert!((model_a.baseline_pass_rate - 0.5).abs() < 1e-9);
        assert!((model_a.optimized_pass_rate - 1.0).abs() < 1e-9);
        assert!((model_a.pass_rate_delta - 0.5).abs() < 1e-9);
        assert_eq!(model_a.baseline_median_latency_ms, Some(10.0));
        assert_eq!(model_a.optimized_median_latency_ms, Some(25.0));
        assert_eq!(model_a.latency_delta_ms, Some(15.0));
        assert!((model_a.baseline_cost_usd - 0.04).abs() < 1e-9);
        assert!((model_a.optimized_cost_usd - 0.06).abs() < 1e-9);
        assert!((model_a.cost_delta_usd - 0.02).abs() < 1e-9);

        let model_b = detail.models.iter().find(|m| m.model == "model-b").unwrap();
        assert!((model_b.baseline_pass_rate - 0.0).abs() < 1e-9);
        assert!((model_b.optimized_pass_rate - 0.5).abs() < 1e-9);
        assert!((model_b.pass_rate_delta - 0.5).abs() < 1e-9);

        // Matrix checks
        assert_eq!(detail.matrix.len(), 4);
        let task2_model_a = detail
            .matrix
            .iter()
            .find(|c| c.task_title == "Task two" && c.model == "model-a")
            .unwrap();
        assert_eq!(task2_model_a.outcome, "improved");
        assert!((task2_model_a.pass_rate_delta - 1.0).abs() < 1e-9);

        let task1_model_a = detail
            .matrix
            .iter()
            .find(|c| c.task_title == "Task one" && c.model == "model-a")
            .unwrap();
        assert_eq!(task1_model_a.outcome, "unchanged_pass");

        let task2_model_b = detail
            .matrix
            .iter()
            .find(|c| c.task_title == "Task two" && c.model == "model-b")
            .unwrap();
        assert_eq!(task2_model_b.outcome, "unchanged_fail");

        // Verify persistence via list_ab_runs & direct SQL
        let conn = db.lock().unwrap();
        let summaries = list_ab_runs(&conn).unwrap();
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].id, detail.id);
        assert!((summaries[0].pass_rate_delta - 0.50).abs() < 1e-9);
        assert_eq!(summaries[0].latency_delta_ms, Some(15.0));
        assert!((summaries[0].cost_delta_usd - 0.04).abs() < 1e-9);
    }

    #[test]
    fn context_ab_validation_checks_inputs_and_missing_entities() {
        let conn = test_db_with_ab();
        let benchmark_id = benchmark_with_tasks(&conn);

        // Missing both artifact_id and optimized_context -> BadRequest
        let err = create_ab_run(
            &conn,
            &StartContextAbRequest {
                benchmark_id,
                models: vec!["model-a".to_string()],
                artifact_id: None,
                optimized_context: Some("   ".to_string()),
                context_label: None,
                attempts_per_task: None,
                concurrency: None,
                max_output_tokens: None,
                spend_limit_usd: None,
                allow_local_exec: false,
            },
        )
        .unwrap_err();
        assert!(matches!(err, AbRunError::BadRequest(_)));

        // Missing benchmark -> NotFound
        let err = create_ab_run(
            &conn,
            &StartContextAbRequest {
                benchmark_id: 9999,
                models: vec!["model-a".to_string()],
                artifact_id: None,
                optimized_context: Some("Use concise answers".to_string()),
                context_label: None,
                attempts_per_task: None,
                concurrency: None,
                max_output_tokens: None,
                spend_limit_usd: None,
                allow_local_exec: false,
            },
        )
        .unwrap_err();
        assert!(matches!(err, AbRunError::NotFound(_)));

        // Missing artifact -> NotFound
        let err = create_ab_run(
            &conn,
            &StartContextAbRequest {
                benchmark_id,
                models: vec!["model-a".to_string()],
                artifact_id: Some(777),
                optimized_context: None,
                context_label: None,
                attempts_per_task: None,
                concurrency: None,
                max_output_tokens: None,
                spend_limit_usd: None,
                allow_local_exec: false,
            },
        )
        .unwrap_err();
        assert!(matches!(err, AbRunError::NotFound(_)));

        // Valid custom context with label succeeds
        let created = create_ab_run(
            &conn,
            &StartContextAbRequest {
                benchmark_id,
                models: vec!["model-a".to_string()],
                artifact_id: None,
                optimized_context: Some("Always double check arithmetic.".to_string()),
                context_label: Some("Custom hint".to_string()),
                attempts_per_task: Some(1),
                concurrency: Some(1),
                max_output_tokens: Some(64),
                spend_limit_usd: Some(0.5),
                allow_local_exec: false,
            },
        )
        .unwrap();
        assert_eq!(created.response.status, "queued");
        assert_eq!(
            created.response.artifact_title.as_deref(),
            Some("Custom hint")
        );
        assert_eq!(created.response.artifact_id, None);
    }

    fn ab_fixture(conn: &Connection, model: &str) -> (i64, i64, i64, Vec<i64>) {
        let benchmark_id = benchmark_with_tasks(conn);
        let created = create_ab_run(
            conn,
            &StartContextAbRequest {
                benchmark_id,
                models: vec![model.to_string()],
                artifact_id: None,
                optimized_context: Some("Use the hint.".to_string()),
                context_label: None,
                attempts_per_task: Some(1),
                concurrency: Some(1),
                max_output_tokens: Some(64),
                spend_limit_usd: None,
                allow_local_exec: false,
            },
        )
        .unwrap();
        let mut stmt = conn
            .prepare("SELECT id FROM benchmark_tasks WHERE benchmark_id = ?1 ORDER BY id ASC")
            .unwrap();
        let task_ids = stmt
            .query_map(params![benchmark_id], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<i64>>>()
            .unwrap();
        (
            created.response.id,
            created.response.baseline_run_id,
            created.response.optimized_run_id,
            task_ids,
        )
    }

    fn set_ab_run_status(conn: &Connection, run_id: i64, status: &str) {
        conn.execute(
            "UPDATE arena_runs SET status=?1 WHERE id=?2",
            params![status, run_id],
        )
        .unwrap();
    }

    fn insert_ab_result(
        conn: &Connection,
        run_id: i64,
        task_id: i64,
        model: &str,
        status: &str,
        cost_usd: f64,
        error_message: Option<&str>,
    ) {
        insert_ab_result_full(
            conn,
            run_id,
            task_id,
            model,
            status,
            cost_usd,
            10,
            error_message,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_ab_result_full(
        conn: &Connection,
        run_id: i64,
        task_id: i64,
        model: &str,
        status: &str,
        cost_usd: f64,
        input_tokens: i64,
        error_message: Option<&str>,
    ) {
        let (response_text, verifier_json) = if status == "error" {
            (
                None,
                json!({
                    "passed": false,
                    "reason": "provider error",
                    "error": error_message.unwrap_or("provider error"),
                })
                .to_string(),
            )
        } else {
            (
                Some("response".to_string()),
                json!({"passed": status == "passed"}).to_string(),
            )
        };
        conn.execute(
            "INSERT INTO arena_results (
                run_id, task_id, model, attempt, status, response_text,
                verifier_output_json, input_tokens, output_tokens, latency_ms,
                cost_usd, error_message, created_at
             ) VALUES (?1,?2,?3,1,?4,?5,?6,?9,10,10,?7,?8,'2026-01-01T00:00:00Z')",
            params![
                run_id,
                task_id,
                model,
                status,
                response_text,
                verifier_json,
                cost_usd,
                error_message,
                input_tokens
            ],
        )
        .unwrap();
    }

    fn cell_for<'a>(
        detail: &'a ContextAbRunDetail,
        task_id: i64,
        model: &str,
    ) -> &'a AbTaskComparisonCell {
        detail
            .matrix
            .iter()
            .find(|c| c.task_id == task_id && c.model == model)
            .unwrap()
    }

    #[test]
    fn ab_both_completed_is_conclusive() {
        let conn = test_db_with_ab();
        let (ab_id, base, opt, tasks) = ab_fixture(&conn, "model-a");
        set_ab_run_status(&conn, base, "completed");
        set_ab_run_status(&conn, opt, "completed");
        for task in &tasks {
            insert_ab_result(&conn, base, *task, "model-a", "passed", 0.01, None);
            insert_ab_result(&conn, opt, *task, "model-a", "passed", 0.01, None);
        }
        let detail = get_ab_run_detail(&conn, ab_id).unwrap().unwrap();
        assert_eq!(detail.status, "completed");
        assert!(detail.comparison_conclusive);
        assert!(detail.cost_comparison_valid);
        assert_eq!(detail.inconclusive_reason, None);
        assert_eq!(detail.matched_evaluated_tasks, 2);
        assert_eq!(detail.baseline_completed_responses, 2);
        assert_eq!(detail.optimized_completed_responses, 2);
        assert_eq!(detail.baseline_skipped, 0);
        assert!((detail.baseline_evaluation_coverage - 1.0).abs() < 1e-9);
        assert_eq!(detail.baseline_evaluated_pass_rate, Some(1.0));
        assert_eq!(detail.optimized_evaluated_pass_rate, Some(1.0));
        assert_eq!(detail.paired_baseline_pass_rate, Some(1.0));
        assert_eq!(detail.paired_optimized_pass_rate, Some(1.0));
        assert_eq!(detail.paired_pass_rate_delta, Some(0.0));
        let model = &detail.models[0];
        assert!(model.comparison_conclusive);
        assert!(model.cost_comparison_valid);
        assert_eq!(model.matched_evaluated_tasks, 2);
    }

    #[test]
    fn ab_completed_baseline_partial_optimized_is_not_conclusive() {
        let conn = test_db_with_ab();
        let (ab_id, base, opt, tasks) = ab_fixture(&conn, "model-a");
        set_ab_run_status(&conn, base, "completed");
        set_ab_run_status(&conn, opt, "partially_completed");
        for task in &tasks {
            insert_ab_result(&conn, base, *task, "model-a", "passed", 0.01, None);
        }
        insert_ab_result(&conn, opt, tasks[0], "model-a", "passed", 0.01, None);
        insert_ab_result(
            &conn,
            opt,
            tasks[1],
            "model-a",
            "error",
            0.0,
            Some("provider failure"),
        );
        let detail = get_ab_run_detail(&conn, ab_id).unwrap().unwrap();
        assert_eq!(detail.status, "partially_completed");
        assert!(!detail.comparison_conclusive);
        assert!(!detail.cost_comparison_valid);
        assert_eq!(detail.optimized_errors, 1);
        assert_eq!(detail.optimized_completed_responses, 1);
        assert!(detail
            .inconclusive_reason
            .as_deref()
            .unwrap_or("")
            .contains("provider error"));
    }

    #[test]
    fn ab_partial_baseline_completed_optimized_is_not_conclusive() {
        let conn = test_db_with_ab();
        let (ab_id, base, opt, tasks) = ab_fixture(&conn, "model-a");
        set_ab_run_status(&conn, base, "partially_completed");
        set_ab_run_status(&conn, opt, "completed");
        for task in &tasks {
            insert_ab_result(&conn, opt, *task, "model-a", "passed", 0.01, None);
        }
        insert_ab_result(&conn, base, tasks[0], "model-a", "passed", 0.01, None);
        insert_ab_result(
            &conn,
            base,
            tasks[1],
            "model-a",
            "error",
            0.0,
            Some("provider failure"),
        );
        let detail = get_ab_run_detail(&conn, ab_id).unwrap().unwrap();
        assert_eq!(detail.status, "partially_completed");
        assert!(!detail.comparison_conclusive);
        assert!(!detail.cost_comparison_valid);
        assert_eq!(detail.baseline_errors, 1);
        assert_eq!(detail.baseline_completed_responses, 1);
    }

    #[test]
    fn ab_both_partially_completed_is_not_conclusive() {
        let conn = test_db_with_ab();
        let (ab_id, base, opt, tasks) = ab_fixture(&conn, "model-a");
        set_ab_run_status(&conn, base, "partially_completed");
        set_ab_run_status(&conn, opt, "partially_completed");
        insert_ab_result(&conn, base, tasks[0], "model-a", "passed", 0.01, None);
        insert_ab_result(
            &conn,
            base,
            tasks[1],
            "model-a",
            "error",
            0.0,
            Some("provider failure"),
        );
        insert_ab_result(&conn, opt, tasks[0], "model-a", "passed", 0.01, None);
        insert_ab_result(
            &conn,
            opt,
            tasks[1],
            "model-a",
            "error",
            0.0,
            Some("provider failure"),
        );
        let detail = get_ab_run_detail(&conn, ab_id).unwrap().unwrap();
        assert_eq!(detail.status, "partially_completed");
        assert!(!detail.comparison_conclusive);
        assert!(!detail.cost_comparison_valid);
        assert_eq!(detail.baseline_errors, 1);
        assert_eq!(detail.optimized_errors, 1);
    }

    #[test]
    fn ab_provider_errors_are_separated_and_never_improved_or_regressed() {
        let conn = test_db_with_ab();
        let (ab_id, base, opt, tasks) = ab_fixture(&conn, "model-a");
        set_ab_run_status(&conn, base, "completed");
        set_ab_run_status(&conn, opt, "provider_failure");
        insert_ab_result(&conn, base, tasks[0], "model-a", "passed", 0.01, None);
        insert_ab_result(&conn, base, tasks[1], "model-a", "failed", 0.01, None);
        insert_ab_result(
            &conn,
            opt,
            tasks[0],
            "model-a",
            "error",
            0.0,
            Some("provider failure"),
        );
        insert_ab_result(
            &conn,
            opt,
            tasks[1],
            "model-a",
            "error",
            0.0,
            Some("provider failure"),
        );
        let detail = get_ab_run_detail(&conn, ab_id).unwrap().unwrap();
        assert_eq!(detail.status, "provider_failure");
        assert!(!detail.comparison_conclusive);
        assert!(!detail.cost_comparison_valid);
        assert_eq!(detail.baseline_failed, 1);
        assert_eq!(detail.baseline_errors, 0);
        assert_eq!(detail.baseline_completed_responses, 2);
        assert_eq!(detail.optimized_failed, 0);
        assert_eq!(detail.optimized_errors, 2);
        assert_eq!(detail.optimized_completed_responses, 0);
        assert_eq!(detail.baseline_evaluated_pass_rate, Some(0.5));
        assert_eq!(detail.optimized_evaluated_pass_rate, None);
        assert!((detail.baseline_pass_rate - 0.5).abs() < 1e-9);
        assert!((detail.optimized_pass_rate - 0.0).abs() < 1e-9);
        assert_eq!(cell_for(&detail, tasks[0], "model-a").outcome, "error");
        assert_eq!(cell_for(&detail, tasks[1], "model-a").outcome, "error");
        let model = &detail.models[0];
        assert_eq!(model.optimized_errors, 2);
        assert_eq!(model.optimized_evaluated_pass_rate, None);
    }

    #[test]
    fn ab_budget_exhaustion_is_not_conclusive() {
        let conn = test_db_with_ab();
        let (ab_id, base, opt, tasks) = ab_fixture(&conn, "model-a");
        set_ab_run_status(&conn, base, "completed");
        set_ab_run_status(&conn, opt, "budget_exhausted");
        for task in &tasks {
            insert_ab_result(&conn, base, *task, "model-a", "passed", 0.01, None);
        }
        insert_ab_result(&conn, opt, tasks[0], "model-a", "passed", 0.01, None);
        let detail = get_ab_run_detail(&conn, ab_id).unwrap().unwrap();
        assert_eq!(detail.status, "budget_exhausted");
        assert!(!detail.comparison_conclusive);
        assert!(!detail.cost_comparison_valid);
        assert_eq!(detail.optimized_skipped, 1);
        assert!((detail.optimized_evaluation_coverage - 0.5).abs() < 1e-9);
        assert_eq!(detail.optimized_evaluated_pass_rate, Some(1.0));
        assert!(detail
            .inconclusive_reason
            .as_deref()
            .unwrap_or("")
            .contains("budget_exhausted"));
    }

    #[test]
    fn ab_paired_metrics_use_only_matched_evaluated_tasks() {
        let conn = test_db_with_ab();
        let (ab_id, base, opt, tasks) = ab_fixture(&conn, "model-a");
        set_ab_run_status(&conn, base, "completed");
        set_ab_run_status(&conn, opt, "completed");
        insert_ab_result(&conn, base, tasks[0], "model-a", "passed", 0.01, None);
        insert_ab_result(&conn, base, tasks[1], "model-a", "passed", 0.01, None);
        insert_ab_result(&conn, opt, tasks[0], "model-a", "failed", 0.01, None);
        let detail = get_ab_run_detail(&conn, ab_id).unwrap().unwrap();
        assert_eq!(detail.matched_evaluated_tasks, 1);
        assert_eq!(detail.paired_baseline_pass_rate, Some(1.0));
        assert_eq!(detail.paired_optimized_pass_rate, Some(0.0));
        assert_eq!(detail.paired_pass_rate_delta, Some(-1.0));
        assert!((detail.baseline_pass_rate - 1.0).abs() < 1e-9);
        assert!((detail.optimized_pass_rate - 0.0).abs() < 1e-9);
        assert_eq!(detail.optimized_skipped, 1);
        assert!(!detail.comparison_conclusive);
        let model = &detail.models[0];
        assert_eq!(model.matched_evaluated_tasks, 1);
        assert_eq!(model.paired_pass_rate_delta, Some(-1.0));
    }

    #[test]
    fn ab_missing_cost_data_invalidates_cost_comparison() {
        let conn = test_db_with_ab();
        let (ab_id, base, opt, tasks) = ab_fixture(&conn, "model-a");
        set_ab_run_status(&conn, base, "completed");
        set_ab_run_status(&conn, opt, "completed");
        for task in &tasks {
            insert_ab_result(&conn, base, *task, "model-a", "passed", 0.0, None);
            insert_ab_result(&conn, opt, *task, "model-a", "passed", 0.01, None);
        }
        let detail = get_ab_run_detail(&conn, ab_id).unwrap().unwrap();
        assert!(!detail.comparison_conclusive);
        assert!(!detail.cost_comparison_valid);
        assert!(detail
            .inconclusive_reason
            .as_deref()
            .unwrap_or("")
            .contains("missing cost"));
        assert!(!detail.models[0].cost_comparison_valid);
    }

    #[test]
    fn ab_verification_failures_are_separated_from_provider_errors() {
        let conn = test_db_with_ab();
        let (ab_id, base, opt, tasks) = ab_fixture(&conn, "model-a");
        set_ab_run_status(&conn, base, "completed");
        set_ab_run_status(&conn, opt, "partially_completed");
        insert_ab_result(&conn, base, tasks[0], "model-a", "failed", 0.01, None);
        insert_ab_result(&conn, base, tasks[1], "model-a", "passed", 0.01, None);
        insert_ab_result(
            &conn,
            opt,
            tasks[0],
            "model-a",
            "error",
            0.0,
            Some("provider failure"),
        );
        insert_ab_result(&conn, opt, tasks[1], "model-a", "passed", 0.01, None);
        let detail = get_ab_run_detail(&conn, ab_id).unwrap().unwrap();
        assert_eq!(detail.status, "partially_completed");
        assert_eq!(detail.baseline_failed, 1);
        assert_eq!(detail.baseline_errors, 0);
        assert_eq!(detail.baseline_completed_responses, 2);
        assert_eq!(detail.optimized_failed, 0);
        assert_eq!(detail.optimized_errors, 1);
        assert_eq!(detail.optimized_completed_responses, 1);
        assert_eq!(detail.baseline_evaluated_pass_rate, Some(0.5));
        assert_eq!(detail.optimized_evaluated_pass_rate, Some(1.0));
        assert!((detail.optimized_pass_rate - 0.5).abs() < 1e-9);
        assert_eq!(cell_for(&detail, tasks[0], "model-a").outcome, "error");
        assert_eq!(
            cell_for(&detail, tasks[1], "model-a").outcome,
            "unchanged_pass"
        );
    }

    #[test]
    fn ab_single_task_run_is_valid_quality_but_not_informative_or_replicated() {
        let conn = test_db_with_ab();
        let (ab_id, base, opt, tasks) = ab_fixture(&conn, "model-a");
        set_ab_run_status(&conn, base, "completed");
        set_ab_run_status(&conn, opt, "completed");
        // One-task benchmark schedule: both runs only ever run task 0.
        conn.execute(
            "UPDATE arena_runs SET total_requests = 1 WHERE id IN (?1, ?2)",
            params![base, opt],
        )
        .unwrap();
        insert_ab_result(&conn, base, tasks[0], "model-a", "passed", 0.01, None);
        insert_ab_result(&conn, opt, tasks[0], "model-a", "failed", 0.01, None);
        let detail = get_ab_run_detail(&conn, ab_id).unwrap().unwrap();
        assert_eq!(detail.matched_evaluated_tasks, 1);
        let integrity = &detail.integrity;
        assert!(integrity.executed);
        assert!(integrity.comparable);
        assert!(integrity.quality_comparison_valid);
        assert!(!integrity.informative);
        assert!(!integrity.replicated);
        assert!(detail.quality_comparison_valid);
        assert!(detail.cost_comparison_valid);
        let model = &detail.models[0];
        assert!(model.integrity.executed);
        assert!(model.integrity.comparable);
        assert!(model.integrity.quality_comparison_valid);
        assert!(!model.integrity.informative);
        assert!(!model.integrity.replicated);
        assert!(model.quality_comparison_valid);
        // Explicit small-sample caveat names the exact matched-task count.
        assert!(
            detail
                .evaluation_caveats
                .iter()
                .any(|c| c.contains("Small sample (n=1 matched tasks)")),
            "{:?}",
            detail.evaluation_caveats
        );
        assert!(model
            .evaluation_caveats
            .iter()
            .any(|c| c.contains("Small sample (n=1 matched tasks)")));
    }

    #[test]
    fn ab_unknown_pricing_decouples_quality_from_cost_comparison() {
        let conn = test_db_with_ab();
        let (ab_id, base, opt, tasks) = ab_fixture(&conn, "model-a");
        set_ab_run_status(&conn, base, "completed");
        set_ab_run_status(&conn, opt, "completed");
        // `model-a` is not an explicitly free model, so a $0 cost means
        // unknown pricing on every evaluated response.
        for task in &tasks {
            insert_ab_result(&conn, base, *task, "model-a", "passed", 0.0, None);
            insert_ab_result(&conn, opt, *task, "model-a", "failed", 0.0, None);
        }
        let detail = get_ab_run_detail(&conn, ab_id).unwrap().unwrap();
        assert!(detail.quality_comparison_valid);
        assert!(!detail.cost_comparison_valid);
        assert!(detail.integrity.executed);
        assert!(detail.integrity.comparable);
        assert!(detail.integrity.quality_comparison_valid);
        assert!(!detail.integrity.cost_comparison_valid);
        // The legacy conclusive flag keeps requiring known pricing.
        assert!(!detail.comparison_conclusive);
        assert!(detail
            .inconclusive_reason
            .as_deref()
            .unwrap_or("")
            .contains("missing cost"));
        let model = &detail.models[0];
        assert!(model.quality_comparison_valid);
        assert!(!model.cost_comparison_valid);
        assert!(model.integrity.quality_comparison_valid);
        assert!(!model.integrity.cost_comparison_valid);
    }

    #[test]
    fn ab_truncation_and_context_overhead_metrics_compute_exact_values() {
        let conn = test_db_with_ab();
        let (ab_id, base, opt, tasks) = ab_fixture(&conn, "model-a");
        set_ab_run_status(&conn, base, "completed");
        set_ab_run_status(&conn, opt, "completed");
        // Baseline: 100 + 120 input tokens; one truncated response.
        insert_ab_result_full(&conn, base, tasks[0], "model-a", "passed", 0.01, 100, None);
        insert_ab_result_full(
            &conn,
            base,
            tasks[1],
            "model-a",
            "passed",
            0.01,
            120,
            Some("provider stop: finish_reason=length"),
        );
        // Optimized: 150 + 190 input tokens; one truncated response.
        insert_ab_result_full(&conn, opt, tasks[0], "model-a", "passed", 0.01, 150, None);
        insert_ab_result_full(
            &conn,
            opt,
            tasks[1],
            "model-a",
            "passed",
            0.01,
            190,
            Some("output was truncated"),
        );
        let detail = get_ab_run_detail(&conn, ab_id).unwrap().unwrap();
        let model = &detail.models[0];
        assert_eq!(model.baseline_truncation_count, 1);
        assert!((model.baseline_truncation_rate - 0.5).abs() < 1e-9);
        assert_eq!(model.optimized_truncation_count, 1);
        assert!((model.optimized_truncation_rate - 0.5).abs() < 1e-9);
        // (150 + 190) - (100 + 120) = 120 extra input tokens for the context.
        assert_eq!(model.context_overhead_input_tokens, 120);
        // Reliability: 2 completed responses out of 2 recorded attempts.
        assert!((model.baseline_provider_reliability - 1.0).abs() < 1e-9);
        assert!((model.optimized_provider_reliability - 1.0).abs() < 1e-9);
    }

    #[test]
    fn ab_two_attempts_per_task_sets_replicated() {
        let conn = test_db_with_ab();
        let (ab_id, base, opt, tasks) = ab_fixture(&conn, "model-a");
        set_ab_run_status(&conn, base, "completed");
        set_ab_run_status(&conn, opt, "completed");
        conn.execute(
            "UPDATE arena_runs SET attempts_per_task = 2 WHERE id IN (?1, ?2)",
            params![base, opt],
        )
        .unwrap();
        for task in &tasks {
            insert_ab_result(&conn, base, *task, "model-a", "passed", 0.01, None);
            insert_ab_result(&conn, opt, *task, "model-a", "passed", 0.01, None);
        }
        let detail = get_ab_run_detail(&conn, ab_id).unwrap().unwrap();
        assert!(detail.integrity.replicated);
        assert!(detail.models[0].integrity.replicated);
        assert!(!detail
            .evaluation_caveats
            .iter()
            .any(|c| c.contains("not replicated")));
    }

    #[test]
    fn experiment_identity_hash_is_deterministic_and_context_labeled() {
        let base = ExperimentIdentity {
            benchmark_id: 7,
            benchmark_revision_hash: "benchmark-rev".to_string(),
            task_set_hash: "task-set".to_string(),
            execution_mode: "structured".to_string(),
            max_output_tokens: 2048,
            max_turns: 8,
            attempts_per_task: 2,
            context_condition: "baseline".to_string(),
            full_context_hash: "baseline".to_string(),
            verifier_version: VERIFIER_VERSION.to_string(),
        };
        let same = base.clone();
        assert_eq!(base.identity_hash(), same.identity_hash());
        assert_eq!(base.identity_hash().len(), 16);
        let mut different = base.clone();
        different.max_output_tokens = 512;
        assert_ne!(base.identity_hash(), different.identity_hash());
        // Baseline context vs hashed context are distinct conditions.
        assert_eq!(compute_context_condition(None), "baseline".to_string());
        assert_eq!(
            compute_context_condition(Some("   ")),
            "baseline".to_string()
        );
        let ctx = compute_context_condition(Some("Always double check arithmetic."));
        assert!(ctx.starts_with("context:"));
        assert_eq!(ctx.len(), "context:".len() + 16);
    }
}

#[cfg(test)]
mod executable_arena_tests {
    use super::*;
    use crate::benchmarks::grounded::compile_benchmark_from_environment;
    use crate::benchmarks::leaderboard::{get_leaderboard_with_mode, LEADERBOARD_MODE_EXPLORATORY};
    use crate::environments::executor::{
        mine_git_episode, verify_fail_to_pass, MineGitRequest, VerifyGateRequest,
    };
    use rusqlite::Connection;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    const CODE_PATCH: &str = "diff --git a/calc.py b/calc.py\n--- a/calc.py\n+++ b/calc.py\n@@ -1,2 +1,2 @@\n def add(a, b):\n-    return a - b\n+    return a + b\n";
    const WRONG_PATCH: &str = "diff --git a/calc.py b/calc.py\n--- a/calc.py\n+++ b/calc.py\n@@ -1,2 +1,2 @@\n def add(a, b):\n-    return a - b\n+    return a * b\n";
    const BAD_PATCH: &str = "diff --git a/calc.py b/calc.py\n--- a/calc.py\n+++ b/calc.py\n@@ -1,2 +1,2 @@\n def missing(a, b):\n-    return a - b\n+    return a + b\n";
    const VERIFY_CMD: &str = "python -m unittest test_calc";

    fn test_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        for sql in [
            include_str!("../../migrations/001_initial.sql"),
            include_str!("../../migrations/007_benchmarks_arena.sql"),
            include_str!("../../migrations/008_environments_lab.sql"),
            include_str!("../../migrations/010_executable_benchmarks.sql"),
        ] {
            conn.execute_batch(sql).unwrap();
        }
        crate::database::ensure_environment_execution_columns(&conn).unwrap();
        conn
    }

    fn git(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn make_repo() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "palinex_arena_patch_test_{}_{}",
            std::process::id(),
            nonce
        ));
        fs::create_dir_all(&dir).unwrap();
        git(&dir, &["init", "-q"]);
        git(&dir, &["config", "user.email", "fixture@example.test"]);
        git(&dir, &["config", "user.name", "Fixture"]);
        fs::write(dir.join("calc.py"), "def add(a, b):\n    return a - b\n").unwrap();
        git(&dir, &["add", "-A"]);
        let status = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["commit", "-q", "-m", "base"])
            .env("GIT_AUTHOR_DATE", "2026-01-01T10:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-01-01T10:00:00Z")
            .status()
            .unwrap();
        assert!(status.success());
        fs::write(dir.join("calc.py"), "def add(a, b):\n    return a + b\n").unwrap();
        fs::write(
            dir.join("test_calc.py"),
            "import unittest\nfrom calc import add\n\nclass TestCalc(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 3), 5)\n\nif __name__ == '__main__':\n    unittest.main()\n",
        )
        .unwrap();
        git(&dir, &["add", "-A"]);
        let status = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["commit", "-q", "-m", "fix and test"])
            .env("GIT_AUTHOR_DATE", "2026-01-02T10:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-01-02T10:00:00Z")
            .status()
            .unwrap();
        assert!(status.success());
        dir
    }

    #[tokio::test]
    async fn git_patch_arena_grades_good_wrong_and_bad_diffs() {
        let db = Arc::new(Mutex::new(test_db()));
        let (env_id, repo) = {
            let conn = db.lock().unwrap();
            let repo = make_repo();
            conn.execute(
                "INSERT INTO environments (
                    name, origin, repo_path, language, verify_cmd, readiness_json, spec_json,
                    checklist_json, status, docker_available, created_at, updated_at
                 ) VALUES ('calc-fix', 'reconstructed', ?1, 'Python', ?2, '{}', ?3, '[]', 'candidate', 0,
                           '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
                params![
                    repo.to_string_lossy().to_string(),
                    VERIFY_CMD,
                    serde_json::json!({
                        "started_at": "2026-01-01T12:00:00Z",
                        "ended_at": "2026-01-02T11:00:00Z",
                        "objective": "Fix add() so the added unit test passes"
                    })
                    .to_string()
                ],
            )
            .unwrap();
            let env_id = conn.last_insert_rowid();
            mine_git_episode(&conn, env_id, &MineGitRequest::default()).unwrap();
            let verified = verify_fail_to_pass(
                &conn,
                env_id,
                &VerifyGateRequest {
                    confirm_execution: true,
                    timeout_secs: Some(30),
                    prefer_docker: Some(false),
                },
            )
            .unwrap();
            assert!(verified.verification.verified_fail_to_pass);
            (env_id, repo)
        };
        let detail = compile_benchmark_from_environment(
            db.clone(),
            None,
            "unconfigured",
            env_id,
            true,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let benchmark_id = detail.benchmark.id;
        let provider = Arc::new(
            MockArenaProvider::new()
                .with_model_default(
                    "model-good",
                    &format!("```diff\n{}\n```", CODE_PATCH.trim()),
                )
                .with_model_default("model-wrong", WRONG_PATCH)
                .with_model_default("model-bad-diff", BAD_PATCH),
        );
        let provider_trait: Arc<dyn ArenaProvider> = provider.clone();
        let run_detail = run_arena(
            db.clone(),
            provider_trait,
            StartArenaRequest {
                benchmark_id,
                models: vec![
                    "model-good".to_string(),
                    "model-wrong".to_string(),
                    "model-bad-diff".to_string(),
                ],
                attempts_per_task: Some(1),
                concurrency: Some(3),
                max_output_tokens: Some(2048),
                spend_limit_usd: None,
                allow_local_exec: true,
                execution_mode: None,
                max_turns: None,
                allow_draft_experimental: true,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(run_detail.results.len(), 3);
        let good = run_detail
            .results
            .iter()
            .find(|r| r.model == "model-good")
            .unwrap();
        assert_eq!(
            good.status, "passed",
            "good verifier output: {}",
            good.verifier_output_json
        );
        let good_out =
            serde_json::from_str::<serde_json::Value>(&good.verifier_output_json).unwrap();
        assert_eq!(good_out["details"]["patch_applied"], true);
        assert_eq!(good_out["details"]["exit_code"], 0);
        let wrong = run_detail
            .results
            .iter()
            .find(|r| r.model == "model-wrong")
            .unwrap();
        assert_eq!(wrong.status, "failed");
        let wrong_out =
            serde_json::from_str::<serde_json::Value>(&wrong.verifier_output_json).unwrap();
        assert_eq!(wrong_out["details"]["patch_applied"], true);
        assert_ne!(wrong_out["details"]["exit_code"], 0);
        let bad = run_detail
            .results
            .iter()
            .find(|r| r.model == "model-bad-diff")
            .unwrap();
        assert_eq!(bad.status, "failed");
        let bad_out = serde_json::from_str::<serde_json::Value>(&bad.verifier_output_json).unwrap();
        assert_eq!(bad_out["details"]["patch_applied"], false);

        let leaderboard = {
            let conn = db.lock().unwrap();
            get_leaderboard_with_mode(
                &conn,
                Some(benchmark_id),
                Some("best_quality"),
                LEADERBOARD_MODE_EXPLORATORY,
            )
            .unwrap()
        };
        let pass_rate = |model: &str| {
            leaderboard
                .models
                .iter()
                .find(|m| m.model == model)
                .map(|m| m.pass_rate)
                .unwrap_or(-1.0)
        };
        assert!((pass_rate("model-good") - 1.0).abs() < 1e-9);
        assert!((pass_rate("model-wrong") - 0.0).abs() < 1e-9);
        assert!((pass_rate("model-bad-diff") - 0.0).abs() < 1e-9);

        // Explicit opt-out refuses local execution safely.
        let provider2 = Arc::new(MockArenaProvider::new().with_model_default(
            "model-good",
            &format!("```diff\n{}\n```", CODE_PATCH.trim()),
        ));
        let provider2_trait: Arc<dyn ArenaProvider> = provider2.clone();
        let refused = run_arena(
            db,
            provider2_trait,
            StartArenaRequest {
                benchmark_id,
                models: vec!["model-good".to_string()],
                attempts_per_task: Some(1),
                concurrency: Some(1),
                max_output_tokens: Some(1024),
                spend_limit_usd: None,
                allow_local_exec: false,
                execution_mode: None,
                max_turns: None,
                allow_draft_experimental: true,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(refused.results.len(), 1);
        assert_eq!(refused.results[0].status, "failed");
        let refused_out =
            serde_json::from_str::<serde_json::Value>(&refused.results[0].verifier_output_json)
                .unwrap();
        assert!(refused_out["reason"]
            .as_str()
            .unwrap_or("")
            .contains("allow_local_exec=true"));
        assert_eq!(refused_out["details"]["execution_mode"], "disabled");
        assert_eq!(provider2.calls(), 1);
        let worktrees = git(&repo, &["worktree", "list", "--porcelain"]);
        assert_eq!(worktrees.matches("worktree ").count(), 1);
        assert!(git(&repo, &["status", "--porcelain"]).trim().is_empty());
        let _ = fs::remove_dir_all(&repo);
    }
}
