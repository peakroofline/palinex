use anyhow::{anyhow, Result};
use chrono::{Duration, NaiveDate, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock};
use tokio::task::JoinSet;

use crate::inference::{CancellationToken, CompletionRequest, CompletionResponse, SemanticBackend};
use crate::redaction::RedactionReport;
use crate::tasks::{
    compact_evidence_for_task, extract_tasks, load_tasks, persist_tasks, TaskExtractionOptions,
    TaskFilter, TaskRecord,
};

use super::cache::{compute_cache_key, get_cached_result, put_cached_result, CachedSemanticEntry};
use super::config::SemanticConfig;
use super::prompt::{
    build_prepared_payload, prepared_to_preview, prepared_to_request, OutboundPreview,
    PreparedTaskPayload,
};
use super::schema::parse_and_validate_semantic_result;

fn job_tokens() -> &'static Mutex<HashMap<String, CancellationToken>> {
    static TOKENS: OnceLock<Mutex<HashMap<String, CancellationToken>>> = OnceLock::new();
    TOKENS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn cancel_job_token(job_id: &str) -> bool {
    let map = job_tokens().lock().unwrap();
    if let Some(token) = map.get(job_id) {
        token.cancel();
        true
    } else {
        false
    }
}

fn register_job_token(job_id: &str, token: CancellationToken) {
    job_tokens()
        .lock()
        .unwrap()
        .insert(job_id.to_string(), token);
}

fn unregister_job_token(job_id: &str) {
    job_tokens().lock().unwrap().remove(job_id);
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[derive(Default)]
pub enum SelectionSpec {
    #[default]
    All,
    SelectedSessions {
        session_ids: Vec<String>,
    },
    Recent {
        from: Option<String>,
        to: Option<String>,
        days: Option<i64>,
    },
    Historical {
        before: Option<String>,
        limit: Option<usize>,
    },
    HighValue {
        limit: Option<usize>,
        min_tool_calls: Option<i64>,
        min_errors: Option<i64>,
        min_cost_usd: Option<f64>,
    },
    RepresentativeSample {
        limit: Option<usize>,
    },
}

impl SelectionSpec {
    pub fn label(&self) -> &'static str {
        match self {
            SelectionSpec::All => "all",
            SelectionSpec::SelectedSessions { .. } => "selected_sessions",
            SelectionSpec::Recent { .. } => "recent",
            SelectionSpec::Historical { .. } => "historical",
            SelectionSpec::HighValue { .. } => "high_value",
            SelectionSpec::RepresentativeSample { .. } => "representative_sample",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AnalysisRequest {
    #[serde(default)]
    pub selection: SelectionSpec,
    #[serde(default)]
    pub preview: bool,
    #[serde(default)]
    pub max_tasks: Option<usize>,
    #[serde(default)]
    pub force_reanalyze: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PrivacySummary {
    pub high_risk_tasks: usize,
    pub medium_risk_tasks: usize,
    pub low_risk_tasks: usize,
    pub blocked_tasks: usize,
    pub total_replacements: usize,
    pub counts: BTreeMap<String, usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskPreviewSummary {
    pub task_key: String,
    pub session_id: String,
    pub source_name: String,
    pub project_id: Option<i64>,
    pub category: String,
    pub tool_calls: i64,
    pub error_count: i64,
    pub human_turns: i64,
    pub evidence_events: usize,
    pub estimated_input_tokens: u64,
    pub redaction_risk: String,
    pub blocked: bool,
    pub cache_hit: bool,
    pub estimated_cost_usd: Option<f64>,
    pub selection_reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreviewResponse {
    pub mode: String,
    pub eligible_tasks: usize,
    pub excluded_tasks: usize,
    pub selected_tasks: usize,
    pub estimated_input_tokens: u64,
    pub estimated_output_tokens: u64,
    pub estimated_cost_usd: Option<f64>,
    pub estimated_cost_upper_usd: Option<f64>,
    pub pricing_configured: bool,
    pub budget_usd: Option<f64>,
    pub within_budget: Option<bool>,
    pub would_run: usize,
    pub cached_tasks: usize,
    pub blocked_tasks: usize,
    pub privacy: PrivacySummary,
    pub tasks: Vec<TaskPreviewSummary>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobSummary {
    pub id: String,
    pub mode: String,
    pub status: String,
    pub budget_usd: Option<f64>,
    pub spent_usd: f64,
    pub estimated_cost_usd: Option<f64>,
    pub pricing_configured: bool,
    pub tasks_total: i64,
    pub tasks_completed: i64,
    pub tasks_failed: i64,
    pub tasks_skipped: i64,
    pub tasks_blocked: i64,
    pub cache_hits: i64,
    pub progress_percent: f64,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredJobConfig {
    request: AnalysisRequest,
    task_keys: Vec<String>,
    force_reanalyze: bool,
    config_hash: String,
}

#[derive(Debug, Clone)]
struct WorkItem {
    task_key: String,
    cache_key: String,
    prepared: PreparedTaskPayload,
    request: CompletionRequest,
    upper_cost_usd: f64,
}

fn today() -> NaiveDate {
    Utc::now().date_naive()
}

fn selection_extraction_options(selection: &SelectionSpec) -> TaskExtractionOptions {
    match selection {
        SelectionSpec::All
        | SelectionSpec::HighValue { .. }
        | SelectionSpec::RepresentativeSample { .. } => TaskExtractionOptions::default(),
        SelectionSpec::SelectedSessions { session_ids } => TaskExtractionOptions {
            session_ids: Some(session_ids.clone()),
            ..Default::default()
        },
        SelectionSpec::Recent { from, to, days } => {
            let (from_day, to_day) = if from.is_none() && to.is_none() && days.is_some() {
                let end = today();
                let start = end - Duration::days(days.unwrap_or(30).max(1) - 1);
                (
                    Some(start.format("%Y-%m-%d").to_string()),
                    Some(end.format("%Y-%m-%d").to_string()),
                )
            } else {
                (from.clone(), to.clone())
            };
            TaskExtractionOptions {
                from: from_day,
                to: to_day,
                ..Default::default()
            }
        }
        SelectionSpec::Historical { before, .. } => TaskExtractionOptions {
            to: before.clone(),
            ..Default::default()
        },
    }
}

struct SelectionOutcome {
    tasks: Vec<TaskRecord>,
    reasons: BTreeMap<String, Vec<String>>,
    excluded_tasks: usize,
}

fn month_bucket(started_at: Option<&str>) -> String {
    started_at
        .filter(|s| s.len() >= 7)
        .map(|s| s[..7].to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn select_tasks(conn: &Connection, request: &AnalysisRequest) -> Result<SelectionOutcome> {
    let opts = selection_extraction_options(&request.selection);
    let all = extract_tasks(conn, &opts)?;
    let mut reasons: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut eligible: Vec<TaskRecord> = Vec::new();
    let mut excluded = 0usize;
    for task in all {
        if task.eligible_for_semantic {
            eligible.push(task);
        } else {
            excluded += 1;
        }
    }
    let mut selected = match &request.selection {
        SelectionSpec::All
        | SelectionSpec::SelectedSessions { .. }
        | SelectionSpec::Recent { .. } => eligible,
        SelectionSpec::Historical { before, limit } => {
            let mut sorted = eligible;
            sorted.sort_by(|a, b| {
                a.started_at
                    .cmp(&b.started_at)
                    .then_with(|| a.task_key.cmp(&b.task_key))
            });
            if let Some(limit) = limit {
                sorted.truncate(*limit);
            }
            let _ = before;
            sorted
        }
        SelectionSpec::HighValue {
            limit,
            min_tool_calls,
            min_errors,
            min_cost_usd,
        } => {
            let min_tc = min_tool_calls.unwrap_or(20);
            let min_err = min_errors.unwrap_or(1);
            let min_cost = min_cost_usd.unwrap_or(0.5);
            let mut chosen = Vec::new();
            for task in eligible {
                let mut r = Vec::new();
                if task.error_count >= min_err {
                    r.push("recorded_errors".to_string());
                }
                if task.tool_calls >= min_tc {
                    r.push("tool_activity".to_string());
                }
                if task.estimated_cost_usd >= min_cost {
                    r.push("estimated_cost".to_string());
                }
                if task.resolution_evidence.test_runs > 0 {
                    r.push("test_evidence".to_string());
                }
                if task.human_interventions.len() >= 2 {
                    r.push("repeated_human_interventions".to_string());
                }
                if !r.is_empty() {
                    reasons.insert(task.task_key.clone(), r);
                    chosen.push(task);
                }
            }
            chosen.sort_by(|a, b| {
                b.error_count
                    .cmp(&a.error_count)
                    .then_with(|| b.tool_calls.cmp(&a.tool_calls))
                    .then_with(|| {
                        b.estimated_cost_usd
                            .partial_cmp(&a.estimated_cost_usd)
                            .unwrap_or(std::cmp::Ordering::Equal)
                    })
                    .then_with(|| a.task_key.cmp(&b.task_key))
            });
            if let Some(limit) = limit {
                chosen.truncate(*limit);
            }
            chosen
        }
        SelectionSpec::RepresentativeSample { limit } => {
            let limit = limit.unwrap_or(30);
            let mut strata: BTreeMap<String, Vec<TaskRecord>> = BTreeMap::new();
            for task in eligible {
                let size_bucket = if task.event_count <= 5 {
                    "small"
                } else if task.event_count <= 50 {
                    "medium"
                } else {
                    "large"
                };
                let key = format!(
                    "{}|{}|{}|{}",
                    task.source_name,
                    task.project_id
                        .map(|v| v.to_string())
                        .unwrap_or_else(|| "unlinked".to_string()),
                    month_bucket(task.started_at.as_deref()),
                    size_bucket
                );
                strata.entry(key).or_default().push(task);
            }
            for (key, list) in strata.iter_mut() {
                list.sort_by(|a, b| a.task_key.cmp(&b.task_key));
                for task in list.iter() {
                    reasons
                        .entry(task.task_key.clone())
                        .or_default()
                        .push(format!("stratum:{key}"));
                }
            }
            let keys: Vec<String> = strata.keys().cloned().collect();
            let mut chosen = Vec::new();
            let mut idx = 0usize;
            while chosen.len() < limit {
                let mut added = false;
                for key in &keys {
                    if let Some(list) = strata.get_mut(key) {
                        if let Some(task) = list.get(idx).cloned() {
                            chosen.push(task);
                            added = true;
                            if chosen.len() >= limit {
                                break;
                            }
                        }
                    }
                }
                if !added {
                    break;
                }
                idx += 1;
            }
            let _ = keys;
            chosen
        }
    };
    if let Some(max) = request.max_tasks {
        selected.truncate(max);
    }
    Ok(SelectionOutcome {
        tasks: selected,
        reasons,
        excluded_tasks: excluded,
    })
}

fn project_sensitive_terms(conn: &Connection, project_id: Option<i64>) -> Result<Vec<String>> {
    let Some(pid) = project_id else {
        return Ok(Vec::new());
    };
    let row: Option<(String, String, Option<String>)> = conn
        .query_row(
            "SELECT name, root_path, git_remote FROM projects WHERE id = ?1",
            params![pid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((name, root, remote)) = row else {
        return Ok(Vec::new());
    };
    let generic = [
        "admin",
        "external",
        "desktop",
        "projects",
        "scratch",
        "test",
        "tests",
        "app",
        "code",
        "src",
        "repo",
        "local",
        "main",
        "tools",
        "python",
        "project",
        "workspace",
        "home",
    ];
    let mut terms = Vec::new();
    let n = name.trim();
    if n.chars().count() >= 4 && !generic.contains(&n.to_ascii_lowercase().as_str()) {
        terms.push(n.to_string());
    }
    if let Some(r) = remote {
        if !r.trim().is_empty() {
            terms.push(r.trim().to_string());
        }
    }
    // Add basename of root if distinctive.
    let basename = root
        .replace('\\', "/")
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string();
    if basename.chars().count() >= 4
        && !generic.contains(&basename.to_ascii_lowercase().as_str())
        && !terms.iter().any(|t| t == &basename)
    {
        terms.push(basename);
    }
    Ok(terms)
}

#[allow(dead_code)] // task/cache_key retained for cache diagnostics and future resume flows
struct PreparedPreviewTask {
    task: TaskRecord,
    prepared: PreparedTaskPayload,
    cache_key: String,
    cache_hit: bool,
    redaction: RedactionReport,
    estimated_cost: Option<f64>,
    upper_cost: Option<f64>,
}

fn prepare_task_for_preview(
    conn: &Connection,
    task: &TaskRecord,
    config: &SemanticConfig,
    force_reanalyze: bool,
    is_mock_hint: bool,
) -> Result<PreparedPreviewTask> {
    let evidence = compact_evidence_for_task(conn, task, &config.evidence_budget)?;
    let terms = project_sensitive_terms(conn, task.project_id)?;
    let prepared = build_prepared_payload(task, &evidence, config, &terms, is_mock_hint)?;
    let cache_key = compute_cache_key(
        &prepared.redacted_evidence_hash,
        &config.prompt_version,
        &config.schema_version,
        &prepared.model,
        &config.redaction_version,
        &config.config_hash(),
    );
    let cache_hit = if force_reanalyze {
        false
    } else {
        get_cached_result(conn, &cache_key)?.is_some()
    };
    let output_est = config
        .preview_output_tokens
        .min(config.inference.max_tokens as u64);
    let estimated_cost = config.estimate_cost_usd(prepared.input_tokens_estimate, output_est);
    let upper_cost = config.estimate_cost_usd(
        prepared.input_tokens_estimate,
        config.inference.max_tokens as u64,
    );
    let redaction = prepared.redaction_report.clone();
    Ok(PreparedPreviewTask {
        task: task.clone(),
        prepared,
        cache_key,
        cache_hit,
        redaction,
        estimated_cost,
        upper_cost,
    })
}

pub fn preview_analysis(
    conn: &Connection,
    request: &AnalysisRequest,
    config: &SemanticConfig,
) -> Result<PreviewResponse> {
    let selection = select_tasks(conn, request)?;
    let is_mock_hint = config.inference.model.is_none();
    let mut privacy = PrivacySummary::default();
    let mut total_input = 0u64;
    let mut total_output = 0u64;
    let mut total_cost = 0.0f64;
    let mut total_upper = 0.0f64;
    let mut any_cost = false;
    let mut any_upper = false;
    let mut summaries = Vec::new();
    let mut would_run = 0usize;
    let mut cached = 0usize;
    let mut blocked = 0usize;

    for task in &selection.tasks {
        let prep =
            prepare_task_for_preview(conn, task, config, request.force_reanalyze, is_mock_hint)?;
        total_input += prep.prepared.input_tokens_estimate;
        total_output += config
            .preview_output_tokens
            .min(config.inference.max_tokens as u64);
        if let Some(c) = prep.estimated_cost {
            any_cost = true;
            total_cost += c;
        }
        if let Some(c) = prep.upper_cost {
            any_upper = true;
            total_upper += c;
        }
        match prep.redaction.risk_level.as_str() {
            "high" => privacy.high_risk_tasks += 1,
            "medium" => privacy.medium_risk_tasks += 1,
            _ => privacy.low_risk_tasks += 1,
        }
        privacy.total_replacements += prep.redaction.total_replacements;
        for (k, v) in &prep.redaction.counts {
            *privacy.counts.entry(k.clone()).or_insert(0) += *v;
        }
        let is_blocked = prep.redaction.blocked_for_automatic;
        if is_blocked {
            privacy.blocked_tasks += 1;
            blocked += 1;
        }
        if prep.cache_hit {
            cached += 1;
        }
        if !is_blocked && !prep.cache_hit {
            would_run += 1;
        }
        summaries.push(TaskPreviewSummary {
            task_key: task.task_key.clone(),
            session_id: task.session_id.clone(),
            source_name: task.source_name.clone(),
            project_id: task.project_id,
            category: task.category.clone(),
            tool_calls: task.tool_calls,
            error_count: task.error_count,
            human_turns: task.human_turns,
            evidence_events: prep.prepared.allowed_event_ids.len(),
            estimated_input_tokens: prep.prepared.input_tokens_estimate,
            redaction_risk: prep.redaction.risk_level.clone(),
            blocked: is_blocked,
            cache_hit: prep.cache_hit,
            estimated_cost_usd: prep.estimated_cost,
            selection_reasons: selection
                .reasons
                .get(&task.task_key)
                .cloned()
                .unwrap_or_default(),
        });
    }
    let pricing_configured = config.pricing_configured();
    let budget = config.budget_usd();
    let within_budget = match (budget, pricing_configured, any_upper) {
        (Some(b), true, true) => Some(total_upper <= b + 1e-9),
        _ => None,
    };
    let mut notes = vec![
        "Preview performs no inference requests and does not modify task results.".to_string(),
        "Token counts are approximate (characters / 4); estimated cost requires configured pricing and is not billing.".to_string(),
    ];
    if !pricing_configured {
        notes.push("Pricing is not configured; estimated cost is unavailable and budget enforcement requires pricing.".to_string());
    }
    if blocked > 0 && !config.inference.allow_high_risk_submission {
        notes.push("High-risk tasks are blocked from automatic submission unless explicit opt-in is enabled.".to_string());
    }
    Ok(PreviewResponse {
        mode: request.selection.label().to_string(),
        eligible_tasks: selection.tasks.len(),
        excluded_tasks: selection.excluded_tasks,
        selected_tasks: selection.tasks.len(),
        estimated_input_tokens: total_input,
        estimated_output_tokens: total_output,
        estimated_cost_usd: if any_cost && pricing_configured {
            Some(total_cost)
        } else {
            None
        },
        estimated_cost_upper_usd: if any_upper && pricing_configured {
            Some(total_upper)
        } else {
            None
        },
        pricing_configured,
        budget_usd: budget,
        within_budget,
        would_run,
        cached_tasks: cached,
        blocked_tasks: blocked,
        privacy,
        tasks: summaries,
        notes,
    })
}

pub fn outbound_preview_for_task(
    conn: &Connection,
    task_key: &str,
    config: &SemanticConfig,
) -> Result<Option<OutboundPreview>> {
    let Some(task) = load_tasks(
        conn,
        Some(&TaskFilter {
            task_key: Some(task_key.to_string()),
            ..Default::default()
        }),
    )?
    .into_iter()
    .next() else {
        return Ok(None);
    };
    let evidence = compact_evidence_for_task(conn, &task, &config.evidence_budget)?;
    let terms = project_sensitive_terms(conn, task.project_id)?;
    let is_mock_hint = config.inference.model.is_none();
    let prepared = build_prepared_payload(&task, &evidence, config, &terms, is_mock_hint)?;
    Ok(Some(prepared_to_preview(&prepared, config)))
}

fn new_job_id() -> String {
    format!(
        "job_{}_{:08x}",
        Utc::now().timestamp_millis(),
        rand::random::<u32>()
    )
}

fn create_job(
    conn: &Connection,
    request: &AnalysisRequest,
    task_keys: &[String],
    config: &SemanticConfig,
    estimated_cost: Option<f64>,
    force_reanalyze: bool,
) -> Result<String> {
    let job_id = new_job_id();
    let now = Utc::now().to_rfc3339();
    let stored = StoredJobConfig {
        request: request.clone(),
        task_keys: task_keys.to_vec(),
        force_reanalyze,
        config_hash: config.config_hash(),
    };
    conn.execute(
        "INSERT INTO semantic_jobs (id, mode, status, config_json, budget_usd, spent_usd,
            estimated_cost_usd, pricing_configured, tasks_total, created_at, started_at)
         VALUES (?1, ?2, 'running', ?3, ?4, 0.0, ?5, ?6, ?7, ?8, ?8)",
        params![
            job_id,
            request.selection.label(),
            serde_json::to_string(&stored)?,
            config.budget_usd(),
            estimated_cost,
            if config.pricing_configured() { 1 } else { 0 },
            task_keys.len() as i64,
            now
        ],
    )?;
    for key in task_keys {
        conn.execute(
            "INSERT OR IGNORE INTO semantic_task_runs (job_id, task_key, cache_key, status, attempts, updated_at)
             VALUES (?1, ?2, '', 'pending', 0, ?3)",
            params![job_id, key, now],
        )?;
    }
    Ok(job_id)
}

pub async fn run_analysis_job(
    db: Arc<Mutex<Connection>>,
    backend: Arc<dyn SemanticBackend>,
    request: AnalysisRequest,
    config: SemanticConfig,
    cancel: CancellationToken,
) -> Result<JobSummary> {
    if request.preview {
        return Err(anyhow!("preview requests must use preview_analysis"));
    }
    if !backend.is_mock() {
        config.inference.model_or_err()?;
    }
    if config.budget_usd().is_some() && !config.pricing_configured() {
        return Err(anyhow!(
            "pricing must be configured (input/output USD per million) to enforce a spending limit"
        ));
    }
    let (job_id, task_keys, preview_est) = {
        let conn = db.lock().unwrap();
        let selection = select_tasks(&conn, &request)?;
        let task_keys: Vec<String> = selection.tasks.iter().map(|t| t.task_key.clone()).collect();
        let preview = preview_analysis(&conn, &request, &config)?;
        persist_tasks(&conn, &selection.tasks)?;
        let job_id = create_job(
            &conn,
            &request,
            &task_keys,
            &config,
            preview.estimated_cost_usd,
            request.force_reanalyze,
        )?;
        (job_id, task_keys, preview.estimated_cost_usd)
    };
    let _ = (task_keys, preview_est);
    register_job_token(&job_id, cancel.clone());
    let result = execute_job(&db, backend, &job_id, &config, &cancel).await;
    unregister_job_token(&job_id);
    match result {
        Ok(summary) => Ok(summary),
        Err(e) => {
            let conn = db.lock().unwrap();
            let now = Utc::now().to_rfc3339();
            let _ = conn.execute(
                "UPDATE semantic_jobs SET status='failed', finished_at=?1, error=?2 WHERE id=?3",
                params![now, sanitize_error(&e.to_string()), job_id],
            );
            Err(e)
        }
    }
}

pub async fn start_analysis_job(
    db: Arc<Mutex<Connection>>,
    backend: Arc<dyn SemanticBackend>,
    request: AnalysisRequest,
    config: SemanticConfig,
    cancel: CancellationToken,
) -> Result<String> {
    if request.preview {
        return Err(anyhow!("preview requests must use preview_analysis"));
    }
    if !backend.is_mock() {
        config.inference.model_or_err()?;
    }
    if config.budget_usd().is_some() && !config.pricing_configured() {
        return Err(anyhow!(
            "pricing must be configured (input/output USD per million) to enforce a spending limit"
        ));
    }
    let job_id = {
        let conn = db.lock().unwrap();
        let selection = select_tasks(&conn, &request)?;
        let task_keys: Vec<String> = selection.tasks.iter().map(|t| t.task_key.clone()).collect();
        let preview = preview_analysis(&conn, &request, &config)?;
        persist_tasks(&conn, &selection.tasks)?;
        create_job(
            &conn,
            &request,
            &task_keys,
            &config,
            preview.estimated_cost_usd,
            request.force_reanalyze,
        )?
    };
    register_job_token(&job_id, cancel.clone());
    let db2 = db.clone();
    let backend2 = backend.clone();
    let config2 = config.clone();
    let cancel2 = cancel.clone();
    let jid = job_id.clone();
    tokio::spawn(async move {
        let result = execute_job(&db2, backend2, &jid, &config2, &cancel2).await;
        if let Err(e) = result {
            let conn = db2.lock().unwrap();
            let now = Utc::now().to_rfc3339();
            let _ = conn.execute(
                "UPDATE semantic_jobs SET status='failed', finished_at=?1, error=?2 WHERE id=?3",
                params![now, sanitize_error(&e.to_string()), jid],
            );
        }
        unregister_job_token(&jid);
    });
    Ok(job_id)
}

pub async fn start_reanalyze_tasks(
    db: Arc<Mutex<Connection>>,
    backend: Arc<dyn SemanticBackend>,
    task_keys: Vec<String>,
    config: SemanticConfig,
    cancel: CancellationToken,
) -> Result<String> {
    if config.budget_usd().is_some() && !config.pricing_configured() {
        return Err(anyhow!(
            "pricing must be configured to enforce a spending limit"
        ));
    }
    if !backend.is_mock() {
        config.inference.model_or_err()?;
    }
    let job_id = {
        let conn = db.lock().unwrap();
        let request = AnalysisRequest {
            selection: SelectionSpec::All,
            preview: false,
            max_tasks: None,
            force_reanalyze: true,
        };
        create_job(&conn, &request, &task_keys, &config, None, true)?
    };
    register_job_token(&job_id, cancel.clone());
    let db2 = db.clone();
    let backend2 = backend.clone();
    let config2 = config.clone();
    let cancel2 = cancel.clone();
    let jid = job_id.clone();
    tokio::spawn(async move {
        let result = execute_job(&db2, backend2, &jid, &config2, &cancel2).await;
        if let Err(e) = result {
            let conn = db2.lock().unwrap();
            let now = Utc::now().to_rfc3339();
            let _ = conn.execute(
                "UPDATE semantic_jobs SET status='failed', finished_at=?1, error=?2 WHERE id=?3",
                params![now, sanitize_error(&e.to_string()), jid],
            );
        }
        unregister_job_token(&jid);
    });
    Ok(job_id)
}

pub async fn resume_job(
    db: Arc<Mutex<Connection>>,
    backend: Arc<dyn SemanticBackend>,
    job_id: &str,
    config: SemanticConfig,
    cancel: CancellationToken,
) -> Result<JobSummary> {
    if config.budget_usd().is_some() && !config.pricing_configured() {
        return Err(anyhow!(
            "pricing must be configured to enforce a spending limit"
        ));
    }
    if !backend.is_mock() {
        config.inference.model_or_err()?;
    }
    {
        let conn = db.lock().unwrap();
        let exists: Option<i64> = conn
            .query_row(
                "SELECT 1 FROM semantic_jobs WHERE id=?1",
                params![job_id],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_none() {
            return Err(anyhow!("semantic job not found: {job_id}"));
        }
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE semantic_jobs SET status='running', cancel_requested=0, finished_at=NULL, error=NULL, started_at=COALESCE(started_at,?1) WHERE id=?2",
            params![now, job_id],
        )?;
        // Retry interrupted running/pending/failed runs; completed runs are skipped.
        conn.execute(
            "UPDATE semantic_task_runs SET status='pending', updated_at=?1
             WHERE job_id=?2 AND status IN ('running','failed','pending')",
            params![now, job_id],
        )?;
        // Recompute progress counters from durable run state.
        let (completed, failed, skipped, blocked): (i64, i64, i64, i64) = conn.query_row(
            "SELECT
                COALESCE(SUM(status='completed'),0),
                COALESCE(SUM(status='failed'),0),
                COALESCE(SUM(status='skipped'),0),
                COALESCE(SUM(status='blocked'),0)
             FROM semantic_task_runs WHERE job_id=?1",
            params![job_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
        let spent: f64 = conn.query_row(
            "SELECT COALESCE(SUM(estimated_cost_usd),0.0) FROM semantic_usage WHERE job_id=?1",
            params![job_id],
            |r| r.get(0),
        )?;
        conn.execute(
            "UPDATE semantic_jobs SET tasks_completed=?1, tasks_failed=?2, tasks_skipped=?3,
                tasks_blocked=?4, spent_usd=?5 WHERE id=?6",
            params![completed, failed, skipped, blocked, spent, job_id],
        )?;
    }
    register_job_token(job_id, cancel.clone());
    let result = execute_job(&db, backend, job_id, &config, &cancel).await;
    unregister_job_token(job_id);
    result
}

pub async fn retry_failed_job(
    db: Arc<Mutex<Connection>>,
    backend: Arc<dyn SemanticBackend>,
    job_id: &str,
    config: SemanticConfig,
    cancel: CancellationToken,
) -> Result<JobSummary> {
    {
        let conn = db.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE semantic_task_runs SET status='pending', last_error=NULL, updated_at=?1
             WHERE job_id=?2 AND status='failed'",
            params![now, job_id],
        )?;
    }
    resume_job(db, backend, job_id, config, cancel).await
}

#[allow(dead_code)] // public service entry point kept alongside start_reanalyze_tasks
pub async fn reanalyze_tasks(
    db: Arc<Mutex<Connection>>,
    backend: Arc<dyn SemanticBackend>,
    task_keys: Vec<String>,
    config: SemanticConfig,
    cancel: CancellationToken,
) -> Result<JobSummary> {
    if config.budget_usd().is_some() && !config.pricing_configured() {
        return Err(anyhow!(
            "pricing must be configured to enforce a spending limit"
        ));
    }
    if !backend.is_mock() {
        config.inference.model_or_err()?;
    }
    let job_id = {
        let conn = db.lock().unwrap();
        let request = AnalysisRequest {
            selection: SelectionSpec::All,
            preview: false,
            max_tasks: None,
            force_reanalyze: true,
        };
        create_job(&conn, &request, &task_keys, &config, None, true)?
    };
    register_job_token(&job_id, cancel.clone());
    let result = execute_job(&db, backend, &job_id, &config, &cancel).await;
    unregister_job_token(&job_id);
    result
}

pub fn request_cancel_job(conn: &Connection, job_id: &str) -> Result<bool> {
    let updated = conn.execute(
        "UPDATE semantic_jobs SET cancel_requested=1 WHERE id=?1 AND status IN ('pending','running')",
        params![job_id],
    )?;
    cancel_job_token(job_id);
    Ok(updated > 0)
}

fn sanitize_error(msg: &str) -> String {
    msg.chars().take(300).collect()
}

fn load_job_summary(conn: &Connection, job_id: &str) -> Result<Option<JobSummary>> {
    let row = conn
        .query_row(
            "SELECT id, mode, status, budget_usd, spent_usd, estimated_cost_usd, pricing_configured,
                    tasks_total, tasks_completed, tasks_failed, tasks_skipped, tasks_blocked,
                    created_at, started_at, finished_at, error
             FROM semantic_jobs WHERE id=?1",
            params![job_id],
            |r| {
                Ok(JobSummary {
                    id: r.get(0)?,
                    mode: r.get(1)?,
                    status: r.get(2)?,
                    budget_usd: r.get(3)?,
                    spent_usd: r.get(4)?,
                    estimated_cost_usd: r.get(5)?,
                    pricing_configured: r.get::<_, i64>(6)? != 0,
                    tasks_total: r.get(7)?,
                    tasks_completed: r.get(8)?,
                    tasks_failed: r.get(9)?,
                    tasks_skipped: r.get(10)?,
                    tasks_blocked: r.get(11)?,
                    cache_hits: 0,
                    progress_percent: 0.0,
                    created_at: r.get(12)?,
                    started_at: r.get(13)?,
                    finished_at: r.get(14)?,
                    error: r.get(15)?,
                })
            },
        )
        .optional()?;
    let Some(mut summary) = row else {
        return Ok(None);
    };
    let cache_hits: i64 = conn.query_row(
        "SELECT COUNT(*) FROM semantic_usage WHERE job_id=?1 AND cache_hit=1",
        params![job_id],
        |r| r.get(0),
    )?;
    summary.cache_hits = cache_hits;
    summary.progress_percent = if summary.tasks_total > 0 {
        ((summary.tasks_completed
            + summary.tasks_failed
            + summary.tasks_skipped
            + summary.tasks_blocked) as f64
            / summary.tasks_total as f64
            * 100.0)
            .clamp(0.0, 100.0)
    } else {
        100.0
    };
    Ok(Some(summary))
}

pub fn get_job_progress(conn: &Connection, job_id: &str) -> Result<Option<JobSummary>> {
    load_job_summary(conn, job_id)
}

pub fn list_jobs(conn: &Connection, limit: i64) -> Result<Vec<JobSummary>> {
    let mut stmt =
        conn.prepare("SELECT id FROM semantic_jobs ORDER BY created_at DESC LIMIT ?1")?;
    let ids = stmt
        .query_map(params![limit.clamp(1, 100)], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut out = Vec::new();
    for id in ids {
        if let Some(s) = load_job_summary(conn, &id)? {
            out.push(s);
        }
    }
    Ok(out)
}

#[allow(clippy::type_complexity)]
async fn execute_job(
    db: &Arc<Mutex<Connection>>,
    backend: Arc<dyn SemanticBackend>,
    job_id: &str,
    config: &SemanticConfig,
    cancel: &CancellationToken,
) -> Result<JobSummary> {
    let (stored, job_row): (StoredJobConfig, (Option<f64>, f64, i64, i64, i64, i64, i64)) = {
        let conn = db.lock().unwrap();
        let config_json: String = conn
            .query_row(
                "SELECT config_json FROM semantic_jobs WHERE id=?1",
                params![job_id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| anyhow!("semantic job not found: {job_id}"))?;
        let stored: StoredJobConfig = serde_json::from_str(&config_json)?;
        let row = conn.query_row(
            "SELECT budget_usd, spent_usd, tasks_completed, tasks_failed, tasks_skipped, tasks_blocked, cancel_requested
             FROM semantic_jobs WHERE id=?1",
            params![job_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )?;
        (stored, row)
    };
    if job_row.6 != 0 {
        let conn = db.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE semantic_jobs SET status='cancelled', finished_at=?1 WHERE id=?2",
            params![now, job_id],
        )?;
        return Ok(load_job_summary(&conn, job_id)?.unwrap());
    }

    let force = stored.force_reanalyze;
    let budget = config.budget_usd();
    let mut spent = job_row.1;
    let mut tasks_completed = job_row.2;
    let mut tasks_failed = job_row.3;
    let mut tasks_skipped = job_row.4;
    let mut tasks_blocked = job_row.5;

    // Load all tasks and index by key.
    let (tasks_by_key, run_status): (HashMap<String, TaskRecord>, HashMap<String, String>) = {
        let conn = db.lock().unwrap();
        let all = load_tasks(&conn, None)?;
        let map: HashMap<String, TaskRecord> =
            all.into_iter().map(|t| (t.task_key.clone(), t)).collect();
        let mut stmt =
            conn.prepare("SELECT task_key, status FROM semantic_task_runs WHERE job_id=?1")?;
        let statuses = stmt
            .query_map(params![job_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        (map, statuses)
    };

    let mut work: Vec<WorkItem> = Vec::new();
    let mut cancelled = cancel.is_cancelled();
    let budget_exceeded = false;
    let is_mock = backend.is_mock();

    // Preparation phase (sync DB work, no awaits).
    {
        let conn = db.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        for task_key in &stored.task_keys {
            if cancel.is_cancelled() {
                cancelled = true;
                break;
            }
            let status = run_status
                .get(task_key)
                .map(String::as_str)
                .unwrap_or("pending");
            if status == "completed" && !force {
                continue;
            }
            let Some(task) = tasks_by_key.get(task_key) else {
                conn.execute(
                    "INSERT INTO semantic_task_runs (job_id, task_key, cache_key, status, attempts, last_error, updated_at)
                     VALUES (?1,?2,'','failed',1,'task not found',?3)
                     ON CONFLICT(job_id, task_key) DO UPDATE SET status='failed', last_error='task not found', updated_at=excluded.updated_at",
                    params![job_id, task_key, now],
                )?;
                tasks_failed += 1;
                continue;
            };
            if !task.eligible_for_semantic {
                conn.execute(
                    "INSERT INTO semantic_task_runs (job_id, task_key, cache_key, status, attempts, last_error, updated_at)
                     VALUES (?1,?2,'','skipped',0,'ineligible: no candidate human request',?3)
                     ON CONFLICT(job_id, task_key) DO UPDATE SET status='skipped', updated_at=excluded.updated_at",
                    params![job_id, task_key, now],
                )?;
                tasks_skipped += 1;
                continue;
            }
            let evidence = compact_evidence_for_task(&conn, task, &config.evidence_budget)?;
            let terms = project_sensitive_terms(&conn, task.project_id)?;
            let prepared = build_prepared_payload(task, &evidence, config, &terms, is_mock)?;
            let cache_key = compute_cache_key(
                &prepared.redacted_evidence_hash,
                &config.prompt_version,
                &config.schema_version,
                &prepared.model,
                &config.redaction_version,
                &config.config_hash(),
            );
            let redaction = prepared.redaction_report.clone();
            if redaction.blocked_for_automatic && !config.inference.allow_high_risk_submission {
                let reason = format!(
                    "blocked by privacy policy: {}",
                    redaction.block_reasons.join("; ")
                );
                conn.execute(
                    "INSERT INTO semantic_task_runs (job_id, task_key, cache_key, status, attempts, last_error, updated_at)
                     VALUES (?1,?2,?3,'blocked',0,?4,?5)
                     ON CONFLICT(job_id, task_key) DO UPDATE SET cache_key=excluded.cache_key, status='blocked', last_error=excluded.last_error, updated_at=excluded.updated_at",
                    params![job_id, task_key, cache_key, reason, now],
                )?;
                conn.execute(
                    "UPDATE tasks SET semantic_status='blocked', updated_at=?1 WHERE task_key=?2",
                    params![now, task_key],
                )?;
                tasks_blocked += 1;
                continue;
            }
            if !force {
                if let Some(entry) = get_cached_result(&conn, &cache_key)? {
                    let result_json = serde_json::to_string(&entry.result)?;
                    conn.execute(
                        "INSERT INTO semantic_task_runs (job_id, task_key, cache_key, status, attempts, result_json, updated_at)
                         VALUES (?1,?2,?3,'completed',0,?4,?5)
                         ON CONFLICT(job_id, task_key) DO UPDATE SET cache_key=excluded.cache_key, status='completed', result_json=excluded.result_json, updated_at=excluded.updated_at",
                        params![job_id, task_key, cache_key, result_json, now],
                    )?;
                    conn.execute(
                        "UPDATE tasks SET semantic_status='completed', semantic_result_json=?1, analysis_cache_key=?2, updated_at=?3 WHERE task_key=?4",
                        params![result_json, cache_key, now, task_key],
                    )?;
                    conn.execute(
                        "INSERT INTO semantic_usage (job_id, task_key, model, prompt_tokens, completion_tokens, total_tokens, estimated_cost_usd, latency_ms, cache_hit, usage_estimated, created_at)
                         VALUES (?1,?2,?3,0,0,0,0.0,0,1,0,?4)",
                        params![job_id, task_key, entry.model, now],
                    )?;
                    tasks_completed += 1;
                    continue;
                }
            }
            let request = prepared_to_request(&prepared, config);
            let upper_cost = config
                .estimate_cost_usd(
                    prepared.input_tokens_estimate,
                    config.inference.max_tokens as u64,
                )
                .unwrap_or(0.0);
            conn.execute(
                "INSERT INTO semantic_task_runs (job_id, task_key, cache_key, status, attempts, updated_at)
                 VALUES (?1,?2,?3,'running',1,?4)
                 ON CONFLICT(job_id, task_key) DO UPDATE SET cache_key=excluded.cache_key, status='running', attempts=semantic_task_runs.attempts+1, last_error=NULL, updated_at=excluded.updated_at",
                params![job_id, task_key, cache_key, now],
            )?;
            work.push(WorkItem {
                task_key: task_key.clone(),
                cache_key,
                prepared,
                request,
                upper_cost_usd: upper_cost,
            });
        }
        conn.execute(
            "UPDATE semantic_jobs SET tasks_completed=?1, tasks_failed=?2, tasks_skipped=?3, tasks_blocked=?4 WHERE id=?5",
            params![tasks_completed, tasks_failed, tasks_skipped, tasks_blocked, job_id],
        )?;
    }

    // Concurrent inference phase.
    let mut join_set: JoinSet<(
        String,
        String,
        Result<CompletionResponse>,
        f64,
        PreparedTaskPayload,
    )> = JoinSet::new();
    let mut next_idx = 0usize;
    let mut reserved = 0.0f64;
    let concurrency = config.inference.concurrency.clamp(1, 16);
    let mut budget_exceeded_after = budget_exceeded;
    let mut cancel_during = cancelled;

    loop {
        if cancel.is_cancelled() {
            cancel_during = true;
            join_set.abort_all();
            break;
        }
        while next_idx < work.len() && join_set.len() < concurrency && !budget_exceeded_after {
            let item = work[next_idx].clone();
            if let Some(b) = budget {
                if spent + reserved + item.upper_cost_usd > b + 1e-9 {
                    budget_exceeded_after = true;
                    break;
                }
            }
            reserved += item.upper_cost_usd;
            let backend_clone = backend.clone();
            let cancel_clone = cancel.clone();
            let request = item.request.clone();
            let task_key = item.task_key.clone();
            let cache_key = item.cache_key.clone();
            let prepared = item.prepared.clone();
            let upper = item.upper_cost_usd;
            join_set.spawn(async move {
                let res = backend_clone.complete(request, &cancel_clone).await;
                (task_key, cache_key, res, upper, prepared)
            });
            next_idx += 1;
        }
        if join_set.is_empty() {
            break;
        }
        let joined = tokio::select! {
            _ = cancel.cancelled() => {
                cancel_during = true;
                join_set.abort_all();
                None
            }
            r = join_set.join_next() => r,
        };
        let Some(joined) = joined else {
            break;
        };
        let (task_key, cache_key, result, upper, prepared) = match joined {
            Ok(v) => v,
            Err(_) => {
                // A cancelled/aborted task; leave its run pending for resume.
                continue;
            }
        };
        reserved = (reserved - upper).max(0.0);
        let conn = db.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        match result {
            Ok(response) => {
                match parse_and_validate_semantic_result(
                    &response.content,
                    &prepared.allowed_event_ids,
                ) {
                    Ok(validated) => {
                        let result_json = serde_json::to_string(&validated)?;
                        let entry = CachedSemanticEntry {
                            cache_key: cache_key.clone(),
                            task_key: task_key.clone(),
                            evidence_hash: prepared.redacted_evidence_hash.clone(),
                            prompt_version: config.prompt_version.clone(),
                            schema_version: config.schema_version.clone(),
                            model: response.model.clone(),
                            redaction_version: config.redaction_version.clone(),
                            config_hash: config.config_hash(),
                            result: validated.clone(),
                            cached_at: now.clone(),
                        };
                        put_cached_result(&conn, &entry)?;
                        conn.execute(
                            "INSERT INTO semantic_task_runs (job_id, task_key, cache_key, status, attempts, result_json, updated_at)
                             VALUES (?1,?2,?3,'completed',1,?4,?5)
                             ON CONFLICT(job_id, task_key) DO UPDATE SET cache_key=excluded.cache_key, status='completed', result_json=excluded.result_json, last_error=NULL, updated_at=excluded.updated_at",
                            params![job_id, task_key, cache_key, result_json, now],
                        )?;
                        let outcome = match validated.resolution.status.as_str() {
                            "claimed_resolved" => "claimed_resolved",
                            "claimed_unresolved" => "claimed_unresolved",
                            "partial" => "partial",
                            _ => "inconclusive",
                        };
                        conn.execute(
                            "UPDATE tasks SET semantic_status='completed', semantic_result_json=?1,
                                analysis_cache_key=?2, category=?3, outcome_classification=?4,
                                updated_at=?5 WHERE task_key=?6",
                            params![
                                result_json,
                                cache_key,
                                validated.category,
                                outcome,
                                now,
                                task_key
                            ],
                        )?;
                        let cost = config.estimate_cost_usd(
                            response.usage.prompt_tokens,
                            response.usage.completion_tokens,
                        );
                        conn.execute(
                            "INSERT INTO semantic_usage (job_id, task_key, model, prompt_tokens, completion_tokens, total_tokens, estimated_cost_usd, latency_ms, cache_hit, usage_estimated, created_at)
                             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,0,?9,?10)",
                            params![
                                job_id,
                                task_key,
                                response.model,
                                response.usage.prompt_tokens as i64,
                                response.usage.completion_tokens as i64,
                                response.usage.total_tokens as i64,
                                cost,
                                response.latency_ms as i64,
                                if response.usage.estimated { 1 } else { 0 },
                                now
                            ],
                        )?;
                        if let Some(c) = cost {
                            spent += c;
                        }
                        tasks_completed += 1;
                        conn.execute(
                            "UPDATE semantic_jobs SET tasks_completed=?1, spent_usd=?2 WHERE id=?3",
                            params![tasks_completed, spent, job_id],
                        )?;
                    }
                    Err(e) => {
                        let msg =
                            sanitize_error(&format!("schema/evidence validation failed: {e}"));
                        conn.execute(
                            "UPDATE semantic_task_runs SET status='failed', last_error=?1, updated_at=?2 WHERE job_id=?3 AND task_key=?4",
                            params![msg, now, job_id, task_key],
                        )?;
                        conn.execute(
                            "UPDATE tasks SET semantic_status='failed', updated_at=?1 WHERE task_key=?2",
                            params![now, task_key],
                        )?;
                        conn.execute(
                            "INSERT INTO semantic_usage (job_id, task_key, model, prompt_tokens, completion_tokens, total_tokens, latency_ms, cache_hit, error, created_at)
                             VALUES (?1,?2,?3,?4,?5,?6,?7,0,?8,?9)",
                            params![
                                job_id,
                                task_key,
                                response.model,
                                response.usage.prompt_tokens as i64,
                                response.usage.completion_tokens as i64,
                                response.usage.total_tokens as i64,
                                response.latency_ms as i64,
                                msg,
                                now
                            ],
                        )?;
                        tasks_failed += 1;
                        conn.execute(
                            "UPDATE semantic_jobs SET tasks_failed=?1 WHERE id=?2",
                            params![tasks_failed, job_id],
                        )?;
                    }
                }
            }
            Err(e) => {
                let msg = sanitize_error(&e.to_string());
                if msg.contains("cancelled") {
                    conn.execute(
                        "UPDATE semantic_task_runs SET status='pending', updated_at=?1 WHERE job_id=?2 AND task_key=?3",
                        params![now, job_id, task_key],
                    )?;
                    cancel_during = true;
                } else {
                    conn.execute(
                        "UPDATE semantic_task_runs SET status='failed', last_error=?1, updated_at=?2 WHERE job_id=?3 AND task_key=?4",
                        params![msg, now, job_id, task_key],
                    )?;
                    conn.execute(
                        "UPDATE tasks SET semantic_status='failed', updated_at=?1 WHERE task_key=?2",
                        params![now, task_key],
                    )?;
                    conn.execute(
                        "INSERT INTO semantic_usage (job_id, task_key, model, latency_ms, cache_hit, error, created_at)
                         VALUES (?1,?2,?3,0,0,?4,?5)",
                        params![job_id, task_key, prepared.model, msg, now],
                    )?;
                    tasks_failed += 1;
                    conn.execute(
                        "UPDATE semantic_jobs SET tasks_failed=?1 WHERE id=?2",
                        params![tasks_failed, job_id],
                    )?;
                }
            }
        }
        if cancel_during {
            join_set.abort_all();
            break;
        }
    }

    // Finalize job status.
    {
        let conn = db.lock().unwrap();
        let now = Utc::now().to_rfc3339();
        // Unspawned/cancelled running runs return to pending so resume can pick them up.
        conn.execute(
            "UPDATE semantic_task_runs SET status='pending', updated_at=?1 WHERE job_id=?2 AND status='running'",
            params![now, job_id],
        )?;
        let status = if cancel_during || cancel.is_cancelled() {
            "cancelled"
        } else if budget_exceeded_after {
            "budget_exceeded"
        } else if tasks_failed > 0 {
            "completed_with_failures"
        } else {
            "completed"
        };
        let error = if status == "budget_exceeded" {
            Some("spending limit reached; remaining tasks left pending".to_string())
        } else if status == "cancelled" {
            Some("cancelled by request; remaining tasks left pending".to_string())
        } else {
            None
        };
        conn.execute(
            "UPDATE semantic_jobs SET status=?1, tasks_completed=?2, tasks_failed=?3, tasks_skipped=?4,
                tasks_blocked=?5, spent_usd=?6, finished_at=?7, error=?8 WHERE id=?9",
            params![
                status,
                tasks_completed,
                tasks_failed,
                tasks_skipped,
                tasks_blocked,
                spent,
                now,
                error,
                job_id
            ],
        )?;
        load_job_summary(&conn, job_id)?.ok_or_else(|| anyhow!("job disappeared"))
    }
}
