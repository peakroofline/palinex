//! Live concurrent multi-model Arena runner.
//!
//! Uses bounded concurrency via `tokio::sync::Semaphore`, persists each
//! completed result immediately, enforces spend limits, and supports
//! cancellation through `CancellationToken`.

use anyhow::{anyhow, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
#[cfg(test)]
use std::collections::HashSet;
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

use crate::inference::{
    BoxFuture, CancellationToken, ChatMessage, CompletionRequest, CompletionResponse,
    FireworksClient, SemanticBackend,
};
use crate::pricing;

use super::builder::get_full_tasks;
use super::schema::{now_rfc3339, parse_constraints_json, BenchmarkTaskFull};
use super::verifiers::verify_task;

fn active_tokens() -> &'static Mutex<HashMap<i64, CancellationToken>> {
    static TOKENS: OnceLock<Mutex<HashMap<i64, CancellationToken>>> = OnceLock::new();
    TOKENS.get_or_init(|| Mutex::new(HashMap::new()))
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArenaRunDetail {
    pub run: ArenaRun,
    pub progress_percent: f64,
    pub tasks: Vec<ArenaTaskInfo>,
    pub matrix: Vec<ArenaMatrixCell>,
    pub results: Vec<ArenaResultRow>,
}

#[derive(Debug, Clone)]
pub struct ArenaRequest {
    #[allow(dead_code)] // carried for provider-side request correlation
    pub task_id: i64,
    pub model: String,
    pub prompt: String,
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
    if let Some(starter) = &task.starter_code {
        if !starter.trim().is_empty() {
            prompt.push_str("\n\nStarter code:\n```\n");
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
    pub fn new(client: FireworksClient) -> Self {
        Self { client }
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

impl ArenaProvider for FireworksArenaProvider {
    fn name(&self) -> &'static str {
        "fireworks"
    }

    fn estimate_cost_usd(&self, request: &ArenaRequest) -> Option<f64> {
        let prompt_tokens = estimate_tokens(request.prompt.chars().count() + 300);
        let output_tokens = request.max_output_tokens as i64;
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
            let completion = CompletionRequest {
                model: request.model.clone(),
                messages: vec![
                    ChatMessage {
                        role: "system".to_string(),
                        content: "Answer the benchmark task. Return only JSON matching the schema: {\"response\": \"<final answer or code only>\"}. Do not wrap the JSON in markdown fences.".to_string(),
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
            let response: CompletionResponse = self.client.complete(completion, cancel).await?;
            let value: serde_json::Value = serde_json::from_str(response.content.trim())
                .map_err(|_| anyhow!("arena model response is not valid JSON"))?;
            let text = value
                .get("response")
                .and_then(|v| v.as_str())
                .ok_or_else(|| anyhow!("arena model response missing string 'response' field"))?
                .to_string();
            let input_tokens = response.usage.prompt_tokens as i64;
            let output_tokens = response.usage.completion_tokens as i64;
            let cost =
                pricing::estimate_cost_usd(&response.model, input_tokens, output_tokens, 0, 0)
                    .cost_usd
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

/// Deterministic mock provider for tests and offline demos.
#[cfg(test)]
pub struct MockArenaProvider {
    answers: HashMap<String, HashMap<String, String>>,
    default_answers: HashMap<String, String>,
    fail_models: HashSet<String>,
    delay_ms: u64,
    cost_per_request_usd: f64,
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
            fail_models: HashSet::new(),
            delay_ms: 0,
            cost_per_request_usd: 0.0,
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
    pub fn with_fail_model(mut self, model: &str) -> Self {
        self.fail_models.insert(model.to_string());
        self
    }
    pub fn with_delay(mut self, delay_ms: u64) -> Self {
        self.delay_ms = delay_ms;
        self
    }
    pub fn with_cost_per_request(mut self, cost_usd: f64) -> Self {
        self.cost_per_request_usd = cost_usd;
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
}

#[cfg(test)]
impl ArenaProvider for MockArenaProvider {
    fn name(&self) -> &'static str {
        "mock"
    }
    fn is_mock(&self) -> bool {
        true
    }
    fn estimate_cost_usd(&self, _request: &ArenaRequest) -> Option<f64> {
        Some(self.cost_per_request_usd)
    }
    fn generate<'a>(
        &'a self,
        request: ArenaRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<ArenaResponse>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.requests.lock().unwrap().push(request.clone());
            if self.delay_ms > 0 {
                tokio::select! {
                    _ = cancel.cancelled() => return Err(anyhow!("inference cancelled")),
                    _ = tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)) => {}
                }
            }
            if cancel.is_cancelled() {
                return Err(anyhow!("inference cancelled"));
            }
            if self.fail_models.contains(&request.model) {
                return Err(anyhow!("mock provider failure for model {}", request.model));
            }
            let response_text = self
                .answers
                .get(&request.model)
                .and_then(|m| m.get(&request.prompt))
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
                latency_ms: self.delay_ms as i64,
                cost_usd: Some(self.cost_per_request_usd),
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

pub fn create_run(conn: &Connection, req: &StartArenaRequest) -> Result<i64> {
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
    let tasks = get_full_tasks(conn, req.benchmark_id)?;
    if tasks.is_empty() {
        return Err(anyhow!("benchmark has no tasks"));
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
    let max_output_tokens = req.max_output_tokens.unwrap_or(512).clamp(32, 8192);
    let spend_limit = req.spend_limit_usd;
    if let Some(limit) = spend_limit {
        if !limit.is_finite() || limit < 0.0 {
            return Err(anyhow!("spend_limit_usd must be a non-negative number"));
        }
    }
    let total_requests = (tasks.len() as i64) * (models.len() as i64) * attempts;
    let now = now_rfc3339();
    conn.execute(
        "INSERT INTO arena_runs (
            benchmark_id, status, models_json, attempts_per_task, concurrency,
            max_output_tokens, spend_limit_usd, total_requests, completed_requests,
            estimated_cost_usd, started_at, finished_at, created_at
         ) VALUES (?1, 'queued', ?2, ?3, ?4, ?5, ?6, ?7, 0, 0.0, NULL, NULL, ?8)",
        params![
            req.benchmark_id,
            serde_json::to_string(&models)?,
            attempts,
            concurrency,
            max_output_tokens,
            spend_limit,
            total_requests,
            now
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
    })
}

pub fn get_run_detail(conn: &Connection, run_id: i64) -> Result<Option<ArenaRunDetail>> {
    let Some(run) = get_run(conn, run_id)? else {
        return Ok(None);
    };
    let mut result_stmt = conn.prepare(
        "SELECT id, run_id, task_id, model, attempt, status, response_text, verifier_output_json,
                input_tokens, output_tokens, latency_ms, cost_usd, error_message, created_at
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
    Ok(Some(ArenaRunDetail {
        run,
        progress_percent: progress,
        tasks,
        matrix,
        results,
    }))
}

#[derive(Clone)]
struct Job {
    task: BenchmarkTaskFull,
    model: String,
    attempt: i64,
    estimate_usd: f64,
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
pub async fn execute_run(
    db: Arc<Mutex<Connection>>,
    provider: Arc<dyn ArenaProvider>,
    run_id: i64,
    cancel: CancellationToken,
) -> Result<()> {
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
    let mut jobs = Vec::new();
    for task in &tasks {
        for model in &run.models {
            for attempt in 1..=run.attempts_per_task {
                jobs.push(Job {
                    task: task.clone(),
                    model: model.clone(),
                    attempt,
                    estimate_usd: 0.0,
                });
            }
        }
    }
    let total_jobs = jobs.len();
    let mut next_idx = 0usize;
    let mut completed = 0i64;
    let mut spent = 0.0f64;
    let mut reserved = 0.0f64;
    let mut budget_stopped = false;
    let mut cancelled = false;
    let semaphore = Arc::new(Semaphore::new(concurrency));
    let mut join_set: JoinSet<(Job, Result<ArenaResponse>)> = JoinSet::new();
    let spend_limit = run.spend_limit_usd;

    while next_idx < total_jobs || !join_set.is_empty() {
        if cancel.is_cancelled() {
            cancelled = true;
            join_set.abort_all();
            break;
        }
        while next_idx < total_jobs && join_set.len() < concurrency && !budget_stopped {
            let mut job = jobs[next_idx].clone();
            let prompt = compose_prompt(&job.task);
            let arena_req = ArenaRequest {
                task_id: job.task.id,
                model: job.model.clone(),
                prompt,
                max_output_tokens: run.max_output_tokens as u32,
                task_key: format!(
                    "arena:{}:{}:{}:{}",
                    run_id, job.task.id, job.model, job.attempt
                ),
            };
            let estimate = provider.estimate_cost_usd(&arena_req);
            if let Some(limit) = spend_limit {
                let Some(est) = estimate else {
                    // Cannot estimate cost: stop scheduling new requests to enforce budget safely.
                    budget_stopped = true;
                    break;
                };
                if spent + reserved + est > limit + 1e-9 {
                    budget_stopped = true;
                    break;
                }
                job.estimate_usd = est;
                reserved += est;
            } else {
                job.estimate_usd = estimate.unwrap_or(0.0);
                reserved += job.estimate_usd;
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
            join_set.spawn(async move {
                let result = provider_clone.generate(arena_req, &cancel_clone).await;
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
        reserved = (reserved - job.estimate_usd).max(0.0);
        if cancel.is_cancelled() {
            cancelled = true;
            join_set.abort_all();
            break;
        }
        let conn = db.lock().unwrap();
        let now = now_rfc3339();
        match result {
            Ok(resp) => {
                let outcome = verify_task(&job.task, &resp.response_text);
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
                        resp.response_text,
                        verifier_json,
                        resp.input_tokens,
                        resp.output_tokens,
                        resp.latency_ms,
                        cost,
                        now
                    ],
                )?;
                spent += cost;
                completed += 1;
                conn.execute(
                    "UPDATE arena_runs SET completed_requests=?1, estimated_cost_usd=?2 WHERE id=?3",
                    params![completed, spent, run_id],
                )?;
            }
            Err(e) => {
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
    let status = if cancelled || cancel.is_cancelled() {
        "cancelled"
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
    let run_id = {
        let conn = db.lock().unwrap();
        create_run(&conn, &req)?
    };
    execute_run(db.clone(), provider, run_id, cancel).await?;
    let conn = db.lock().unwrap();
    get_run_detail(&conn, run_id)?.ok_or_else(|| anyhow!("arena run not found after execution"))
}

pub async fn start_arena_run(
    db: Arc<Mutex<Connection>>,
    provider: Arc<dyn ArenaProvider>,
    req: StartArenaRequest,
    cancel: CancellationToken,
) -> Result<i64> {
    let run_id = {
        let conn = db.lock().unwrap();
        create_run(&conn, &req)?
    };
    active_tokens()
        .lock()
        .unwrap()
        .insert(run_id, cancel.clone());
    let db2 = db.clone();
    tokio::spawn(async move {
        let result = execute_run(db2.clone(), provider, run_id, cancel).await;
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
    Ok(run_id)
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
                    validation_status: None,
                    validation_report_json: None,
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
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(detail.run.status, "completed");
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
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(detail.results.len(), 2);
        assert!(detail.results.iter().all(|r| r.status == "error"));
        assert!(detail.results.iter().all(|r| r.error_message.is_some()));
    }
}
