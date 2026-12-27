//! Personal leaderboard aggregation and objective recommendations.

use anyhow::{anyhow, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use super::runner::{
    compute_context_condition, compute_full_context_hash, context_condition_from_full_hash,
    ExperimentIdentity, VERIFIER_VERSION,
};

pub const OBJECTIVES: &[&str] = &[
    "best_quality",
    "best_value",
    "lowest_latency",
    "open_weight_best",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CategoryMetrics {
    pub attempts: i64,
    pub passed: i64,
    pub failed: i64,
    pub errors: i64,
    pub pass_rate: f64,
    pub median_latency_ms: Option<f64>,
    pub cost_usd: f64,
    pub tasks_evaluated: i64,
}

/// Leaderboard comparison modes.
/// - `exploratory`: historical behavior; every recorded attempt counts.
/// - `matched`: comparative recommendations are restricted to the shared task
///   intersection across compared models so easy-vs-hard workload skews can
///   never produce misleading recommendations.
pub const LEADERBOARD_MODE_MATCHED: &str = "matched";
pub const LEADERBOARD_MODE_EXPLORATORY: &str = "exploratory";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkloadWeight {
    pub category: String,
    pub observed_tasks: i64,
    pub weight: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelLeaderboard {
    pub model: String,
    pub open_weight: bool,
    pub attempts: i64,
    pub passed: i64,
    pub failed: i64,
    pub errors: i64,
    pub tasks_evaluated: i64,
    pub pass_rate: f64,
    pub median_latency_ms: Option<f64>,
    pub total_cost_usd: f64,
    pub cost_per_pass: Option<f64>,
    pub weighted_pass_rate: Option<f64>,
    pub weighted_coverage: Option<f64>,
    pub missing_categories: Vec<String>,
    pub category_breakdown: BTreeMap<String, CategoryMetrics>,
    /// Provider errors divided by all recorded attempts. Reported separately
    /// so provider failures are never conflated with test failures.
    #[serde(default)]
    pub provider_error_rate: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelRecommendation {
    pub model: String,
    pub objective: String,
    pub reason: String,
    pub pass_rate: f64,
    pub weighted_pass_rate: Option<f64>,
    pub cost_per_pass: Option<f64>,
    pub median_latency_ms: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Recommendations {
    pub best_quality: Option<ModelRecommendation>,
    pub best_value: Option<ModelRecommendation>,
    pub lowest_latency: Option<ModelRecommendation>,
    pub open_weight_best: Option<ModelRecommendation>,
    /// Cheapest model suited to run every matched task first (escalation policy).
    #[serde(default)]
    pub daily_driver: Option<ModelRecommendation>,
    /// Strongest model used for escalating tasks the daily driver failed.
    #[serde(default)]
    pub escalation_model: Option<ModelRecommendation>,
}

/// Escalation policy simulator computed strictly from matched per-task
/// pass/fail outcomes: "use the cheaper daily driver first; escalate only the
/// tasks it failed to the strongest model".
pub const ESCALATION_SIMULATION_NOTE: &str =
    "Retrospective hypothetical simulation on matched tasks; not live routed inference.";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EscalationSimulation {
    pub always_frontier_model: String,
    pub always_frontier_pass_rate: f64,
    pub always_frontier_cost_usd: f64,
    pub daily_driver_model: String,
    pub escalation_model: String,
    pub simulated_pass_rate: f64,
    pub simulated_cost_usd: f64,
    pub estimated_cost_reduction_pct: f64,
    /// Task ids in the matched intersection the simulation was computed over.
    pub matched_tasks: Vec<i64>,
    /// Explicit caveat describing the simulation as retrospective and hypothetical.
    #[serde(default)]
    pub note: String,
}

/// A task where multiple models attempted it, none passed, and every failure
/// was a verification failure (no provider errors). This usually indicates a
/// prompt or answer-key harness bug rather than model incapability.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuspectTask {
    pub task_id: i64,
    pub benchmark_id: Option<i64>,
    pub task_title: Option<String>,
    pub models_attempted: i64,
    pub models_passed: i64,
    pub verification_failures: i64,
    pub provider_errors: i64,
    pub warning: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaderboardResponse {
    pub benchmark_id: Option<i64>,
    pub workload_total_tasks: i64,
    pub workload_weights: Vec<WorkloadWeight>,
    pub models: Vec<ModelLeaderboard>,
    pub recommendations: Recommendations,
    pub objective: Option<String>,
    pub selected_recommendation: Option<ModelRecommendation>,
    pub notes: Vec<String>,
    /// `"exploratory"` or `"matched"`.
    #[serde(default)]
    pub mode: String,
    /// Set when matched-mode recommendations are withheld (for example, fewer
    /// than 2 models share at least one matched task).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_caveat: Option<String>,
    /// Task ids in the shared matched intersection (matched mode only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_tasks: Option<Vec<i64>>,
    /// Escalation policy simulation (matched mode only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escalation_simulation: Option<EscalationSimulation>,
    /// Tasks with a 0% pass rate across multiple models and no provider errors.
    #[serde(default)]
    pub suspect_tasks: Vec<SuspectTask>,
    /// Explicit caveats about excluded or non-comparable evidence.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub caveats: Vec<String>,
}

/// Canonical workload-category taxonomy. Overlapping historical labels (for
/// example `bug_fixing` vs `bug_fix_debug`, `refactoring` vs `refactor`) map to
/// one canonical key so the Leaderboard never renders duplicate overlapping
/// categories side by side (for example `bug_fix_debug 8%` and
/// `bug_fixing 0%`).
fn normalize_category(raw: Option<&str>) -> String {
    let normalized = raw
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "uncategorized".to_string());
    let canonical = match normalized.as_str() {
        "bug_fixing" | "bug_fix" | "bugfix" | "bugfixing" | "bug_fixes" | "defect_fix"
        | "hotfix" | "debugging" | "debugging_repair" | "debug" => "bug_fix_debug",
        "refactoring" | "refactorings" | "code_refactor" | "restructure" | "cleanup"
        | "clean_up" => "refactor",
        "feature" | "features" | "feat" | "feature_development" => "feature_dev",
        "test" | "tests" | "test_writing" | "testing_debug" | "qa" => "testing",
        "docs" | "doc" | "documentation_update" => "documentation",
        "repo_understanding" | "research" | "code_review" => "repo_understanding_research",
        "env_setup" | "environment_setup" | "setup" | "config" | "configuration"
        | "dependencies" => "env_setup_config_deps",
        "architecture" | "planning" | "design" => "architecture_planning",
        "data_extraction" | "data_processing" | "etl" => "data_transformation",
        _ => return normalized,
    };
    canonical.to_string()
}

fn median(values: &[f64]) -> Option<f64> {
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

fn is_open_weight_model(model: &str) -> bool {
    let m = model.to_lowercase();
    [
        "deepseek",
        "qwen",
        "llama",
        "minimax",
        "kimi",
        "moonshot",
        "mistral",
        "mixtral",
        "openrouter",
        "glm",
        "muse",
        "beam",
        "space-bunny",
        "space_bunny",
        "open-weight",
        "open_weight",
    ]
    .iter()
    .any(|needle| m.contains(needle))
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1",
        params![name],
        |_| Ok(()),
    )
    .is_ok()
}

/// Column names present on a table (lowercased). Used so optional
/// experimental-configuration columns are only queried when they really exist.
fn table_columns(conn: &Connection, table: &str) -> BTreeSet<String> {
    let mut cols = BTreeSet::new();
    if let Ok(mut stmt) = conn.prepare(&format!("PRAGMA table_info({table})")) {
        if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(1)) {
            for name in rows.flatten() {
                cols.insert(name.to_ascii_lowercase());
            }
        }
    }
    cols
}

/// Context conditions for optimized runs of Context A/B pairs. New rows carry
/// `arena_ab_runs.full_context_hash`; legacy rows fall back to hashing the
/// persisted 240-char `context_preview`. Baseline runs remain `"baseline"`.
fn load_ab_context_conditions(conn: &Connection) -> BTreeMap<i64, String> {
    let mut map = BTreeMap::new();
    if !table_exists(conn, "arena_ab_runs") {
        return map;
    }
    let columns = table_columns(conn, "arena_ab_runs");
    let sql = if columns.contains("full_context_hash") {
        "SELECT optimized_run_id, context_preview, full_context_hash FROM arena_ab_runs"
    } else {
        "SELECT optimized_run_id, context_preview, NULL FROM arena_ab_runs"
    };
    if let Ok(mut stmt) = conn.prepare(sql) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        }) {
            for (run_id, preview, full_hash) in rows.flatten() {
                let condition = match full_hash.filter(|h| !h.trim().is_empty()) {
                    Some(hash) => context_condition_from_full_hash(&hash),
                    None => compute_context_condition(preview.as_deref()),
                };
                map.insert(run_id, condition);
            }
        }
    }
    map
}

pub fn load_workload_weights(conn: &Connection) -> Result<(Vec<WorkloadWeight>, i64)> {
    if !table_exists(conn, "tasks") {
        return Ok((Vec::new(), 0));
    }
    let mut stmt = conn.prepare(
        "SELECT category, COUNT(*) FROM tasks
         WHERE category IS NOT NULL AND trim(category) != ''
         GROUP BY category ORDER BY category ASC",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    let mut counts: BTreeMap<String, i64> = BTreeMap::new();
    for row in rows {
        let (cat, count) = row?;
        let key = normalize_category(Some(&cat));
        *counts.entry(key).or_insert(0) += count;
    }
    let total: i64 = counts.values().sum();
    if total == 0 {
        return Ok((Vec::new(), 0));
    }
    let mut weights: Vec<WorkloadWeight> = counts
        .into_iter()
        .map(|(category, observed_tasks)| WorkloadWeight {
            category,
            observed_tasks,
            weight: observed_tasks as f64 / total as f64,
        })
        .collect();
    weights.sort_by(|a, b| {
        b.weight
            .partial_cmp(&a.weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.category.cmp(&b.category))
    });
    Ok((weights, total))
}

#[derive(Default)]
struct CatAcc {
    attempts: i64,
    passed: i64,
    failed: i64,
    errors: i64,
    latencies: Vec<f64>,
    cost: f64,
    tasks: BTreeSet<i64>,
}

impl CatAcc {
    fn finish(&self) -> CategoryMetrics {
        CategoryMetrics {
            attempts: self.attempts,
            passed: self.passed,
            failed: self.failed,
            errors: self.errors,
            pass_rate: if self.attempts > 0 {
                self.passed as f64 / self.attempts as f64
            } else {
                0.0
            },
            median_latency_ms: if self.attempts > 0 {
                median(&self.latencies)
            } else {
                None
            },
            cost_usd: self.cost,
            tasks_evaluated: self.tasks.len() as i64,
        }
    }
}

#[derive(Default)]
struct ModelAcc {
    attempts: i64,
    passed: i64,
    failed: i64,
    errors: i64,
    latencies: Vec<f64>,
    cost: f64,
    tasks: BTreeSet<i64>,
    categories: BTreeMap<String, CatAcc>,
}

fn recommendation(
    model: &ModelLeaderboard,
    objective: &str,
    reason: String,
) -> ModelRecommendation {
    ModelRecommendation {
        model: model.model.clone(),
        objective: objective.to_string(),
        reason,
        pass_rate: model.pass_rate,
        weighted_pass_rate: model.weighted_pass_rate,
        cost_per_pass: model.cost_per_pass,
        median_latency_ms: model.median_latency_ms,
    }
}

/// A model must have at least one completed (passed or failed) provider call
/// to be recommendable. Error-only models with zero completed calls are never
/// recommended.
fn has_completed_calls(model: &ModelLeaderboard) -> bool {
    model.passed + model.failed > 0
}

fn choose_best_quality(models: &[ModelLeaderboard]) -> Option<ModelRecommendation> {
    let mut candidates: Vec<&ModelLeaderboard> = models
        .iter()
        .filter(|m| m.attempts > 0 && has_completed_calls(m))
        .collect();
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|a, b| {
        b.pass_rate
            .partial_cmp(&a.pass_rate)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.weighted_pass_rate
                    .unwrap_or(-1.0)
                    .partial_cmp(&a.weighted_pass_rate.unwrap_or(-1.0))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| {
                a.cost_per_pass
                    .unwrap_or(f64::INFINITY)
                    .partial_cmp(&b.cost_per_pass.unwrap_or(f64::INFINITY))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| {
                a.median_latency_ms
                    .unwrap_or(f64::INFINITY)
                    .partial_cmp(&b.median_latency_ms.unwrap_or(f64::INFINITY))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.model.cmp(&b.model))
    });
    let best = candidates[0];
    Some(recommendation(
        best,
        "best_quality",
        format!(
            "Highest recorded pass rate ({:.1}%) across {} attempt(s).",
            best.pass_rate * 100.0,
            best.attempts
        ),
    ))
}

fn choose_best_value(models: &[ModelLeaderboard]) -> Option<ModelRecommendation> {
    let mut candidates: Vec<&ModelLeaderboard> = models
        .iter()
        .filter(|m| m.attempts > 0 && m.passed > 0 && m.cost_per_pass.is_some())
        .collect();
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|a, b| {
        a.cost_per_pass
            .unwrap_or(f64::INFINITY)
            .partial_cmp(&b.cost_per_pass.unwrap_or(f64::INFINITY))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.pass_rate
                    .partial_cmp(&a.pass_rate)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.model.cmp(&b.model))
    });
    let best = candidates[0];
    Some(recommendation(
        best,
        "best_value",
        format!(
            "Lowest recorded cost per pass (${:.6}) with {} pass(es).",
            best.cost_per_pass.unwrap_or(0.0),
            best.passed
        ),
    ))
}

fn choose_lowest_latency(models: &[ModelLeaderboard]) -> Option<ModelRecommendation> {
    let mut candidates: Vec<&ModelLeaderboard> = models
        .iter()
        .filter(|m| m.attempts > 0 && has_completed_calls(m) && m.median_latency_ms.is_some())
        .collect();
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|a, b| {
        a.median_latency_ms
            .unwrap_or(f64::INFINITY)
            .partial_cmp(&b.median_latency_ms.unwrap_or(f64::INFINITY))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.pass_rate
                    .partial_cmp(&a.pass_rate)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.model.cmp(&b.model))
    });
    let best = candidates[0];
    Some(recommendation(
        best,
        "lowest_latency",
        format!(
            "Lowest recorded median latency ({:.1} ms).",
            best.median_latency_ms.unwrap_or(0.0)
        ),
    ))
}

fn choose_open_weight_best(models: &[ModelLeaderboard]) -> Option<ModelRecommendation> {
    let mut candidates: Vec<&ModelLeaderboard> = models
        .iter()
        .filter(|m| m.open_weight && m.attempts > 0 && has_completed_calls(m))
        .collect();
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|a, b| {
        b.pass_rate
            .partial_cmp(&a.pass_rate)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                b.weighted_pass_rate
                    .unwrap_or(-1.0)
                    .partial_cmp(&a.weighted_pass_rate.unwrap_or(-1.0))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.model.cmp(&b.model))
    });
    let best = candidates[0];
    Some(recommendation(
        best,
        "open_weight_best",
        format!(
            "Highest recorded pass rate among open-weight model labels ({:.1}%).",
            best.pass_rate * 100.0
        ),
    ))
}

/// Matched-key for a per-task outcome: the task id plus the persisted
/// experimental identity hash. Runs that share a task but differ on any
/// configuration dimension (task set, context, max output tokens, execution
/// mode, verifier version, attempts) are never blended into the same matched
/// cell. Matched mode additionally restricts rows to completed runs on
/// validated tasks and excludes legacy runs without a persisted identity.
type MatchedKey = (i64, String);

#[derive(Default, Clone)]
struct MatchedCell {
    identity: Option<ExperimentIdentity>,
    passed: i64,
    failed: i64,
    errors: i64,
    latencies: Vec<f64>,
    cost: f64,
}

impl MatchedCell {
    fn has_test_outcome(&self) -> bool {
        self.passed + self.failed > 0
    }

    fn task_passed(&self) -> bool {
        let attempts = self.passed + self.failed;
        attempts > 0 && self.passed == attempts
    }
}

pub fn get_leaderboard_with_mode(
    conn: &Connection,
    benchmark_id: Option<i64>,
    objective: Option<&str>,
    mode: &str,
) -> Result<LeaderboardResponse> {
    let mode_norm = mode.trim().to_ascii_lowercase();
    if !matches!(
        mode_norm.as_str(),
        LEADERBOARD_MODE_MATCHED | LEADERBOARD_MODE_EXPLORATORY
    ) {
        return Err(anyhow!(
            "mode '{}' must be 'matched' or 'exploratory'",
            mode_norm
        ));
    }
    let matched_mode = mode_norm == LEADERBOARD_MODE_MATCHED;
    let objective_norm = objective
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());
    if let Some(ref obj) = objective_norm {
        if !OBJECTIVES.contains(&obj.as_str()) {
            return Err(anyhow!(
                "objective '{}' must be one of {:?}",
                obj,
                OBJECTIVES
            ));
        }
    }
    let (weights, workload_total) = load_workload_weights(conn)?;
    let mut accs: BTreeMap<String, ModelAcc> = BTreeMap::new();
    // Per (model -> matched task key) aggregates for matched-mode analysis.
    // Provider `error` rows are tracked separately and never counted as test
    // failures in matched mode.
    let mut matched_cells: BTreeMap<String, BTreeMap<MatchedKey, MatchedCell>> = BTreeMap::new();
    #[derive(Default)]
    struct SuspectAcc {
        benchmark_id: Option<i64>,
        title: Option<String>,
        models: BTreeSet<String>,
        passed_models: BTreeSet<String>,
        failed_models: BTreeSet<String>,
        verification_failures: i64,
        provider_errors: i64,
    }
    let mut suspect_accs: BTreeMap<i64, SuspectAcc> = BTreeMap::new();
    let mut legacy_unidentified_runs: BTreeSet<i64> = BTreeSet::new();
    if table_exists(conn, "arena_results") && table_exists(conn, "benchmark_tasks") {
        // Only query arena_runs columns that actually exist. Runs without a
        // persisted experimental identity are never promoted into matched mode.
        let run_columns = table_columns(conn, "arena_runs");
        let ab_context_conditions = load_ab_context_conditions(conn);
        let column_expr = |name: &str| -> &'static str {
            match name {
                "execution_mode" if run_columns.contains("execution_mode") => "ar.execution_mode",
                "system_context" if run_columns.contains("system_context") => "ar.system_context",
                "context_hash" if run_columns.contains("context_hash") => "ar.context_hash",
                "identity_hash" if run_columns.contains("identity_hash") => "ar.identity_hash",
                "identity_json" if run_columns.contains("identity_json") => "ar.identity_json",
                "task_set_hash" if run_columns.contains("task_set_hash") => "ar.task_set_hash",
                "verifier_version" if run_columns.contains("verifier_version") => {
                    "ar.verifier_version"
                }
                "benchmark_revision_hash" if run_columns.contains("benchmark_revision_hash") => {
                    "ar.benchmark_revision_hash"
                }
                "max_turns" if run_columns.contains("max_turns") => "ar.max_turns",
                _ => "NULL",
            }
        };
        let exec_mode_expr = column_expr("execution_mode");
        let system_context_expr = column_expr("system_context");
        let context_hash_expr = column_expr("context_hash");
        let identity_hash_expr = column_expr("identity_hash");
        let identity_json_expr = column_expr("identity_json");
        let task_set_hash_expr = column_expr("task_set_hash");
        let verifier_version_expr = column_expr("verifier_version");
        let benchmark_revision_hash_expr = column_expr("benchmark_revision_hash");
        let max_turns_expr = column_expr("max_turns");
        // An answer that reached the token limit is a failure of the model. Other
        // errors, such as a lost connection, say nothing about it.
        let sql = format!(
            "SELECT r.model, \
             CASE WHEN r.status='error' AND (r.error_message LIKE '%finish_reason=length%' \
                       OR r.error_message LIKE '%agent did not finish in%') \
                  THEN 'failed' ELSE r.status END, \
             r.task_id, t.category, r.latency_ms, r.cost_usd, \
             ar.benchmark_id, ar.status, t.validation_status, ar.max_output_tokens, \
             ar.attempts_per_task, {exec_mode_expr}, {system_context_expr}, \
             {context_hash_expr}, ar.id, t.title, {identity_hash_expr}, \
             {identity_json_expr}, {task_set_hash_expr}, {verifier_version_expr}, \
             {benchmark_revision_hash_expr}, {max_turns_expr}
             FROM arena_results r
             JOIN benchmark_tasks t ON t.id = r.task_id
             LEFT JOIN arena_runs ar ON ar.id = r.run_id
             WHERE r.status IN ('passed','failed','error')
               AND (?1 IS NULL OR ar.benchmark_id = ?1)",
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![benchmark_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, f64>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<i64>>(9)?,
                r.get::<_, Option<i64>>(10)?,
                r.get::<_, Option<String>>(11)?,
                r.get::<_, Option<String>>(12)?,
                r.get::<_, Option<String>>(13)?,
                r.get::<_, Option<i64>>(14)?,
                r.get::<_, Option<String>>(15)?,
                r.get::<_, Option<String>>(16)?,
                r.get::<_, Option<String>>(17)?,
                r.get::<_, Option<String>>(18)?,
                r.get::<_, Option<String>>(19)?,
                r.get::<_, Option<String>>(20)?,
                r.get::<_, Option<i64>>(21)?,
            ))
        })?;
        for row in rows {
            let (
                model,
                status,
                task_id,
                category,
                latency_ms,
                cost_usd,
                row_benchmark_id,
                run_status,
                task_validation_status,
                row_max_output_tokens,
                row_attempts_per_task,
                row_execution_mode,
                row_system_context,
                row_context_hash,
                row_run_id,
                row_task_title,
                row_identity_hash,
                row_identity_json,
                row_task_set_hash,
                row_verifier_version,
                row_benchmark_revision_hash,
                row_max_turns,
            ) = row?;
            let suspect = suspect_accs.entry(task_id).or_default();
            suspect.benchmark_id = suspect.benchmark_id.or(row_benchmark_id);
            if suspect.title.is_none() {
                suspect.title = row_task_title;
            }
            suspect.models.insert(model.clone());
            match status.as_str() {
                "passed" => {
                    suspect.passed_models.insert(model.clone());
                }
                "failed" => {
                    suspect.verification_failures += 1;
                    suspect.failed_models.insert(model.clone());
                }
                "error" => suspect.provider_errors += 1,
                _ => {}
            }
            let acc = accs.entry(model.clone()).or_default();
            let cat_key = normalize_category(category.as_deref());
            let cat = acc.categories.entry(cat_key).or_default();
            acc.attempts += 1;
            cat.attempts += 1;
            acc.tasks.insert(task_id);
            cat.tasks.insert(task_id);
            acc.cost += cost_usd;
            cat.cost += cost_usd;
            match status.as_str() {
                "passed" => {
                    acc.passed += 1;
                    cat.passed += 1;
                    acc.latencies.push(latency_ms as f64);
                    cat.latencies.push(latency_ms as f64);
                }
                "failed" => {
                    acc.failed += 1;
                    cat.failed += 1;
                    // Older runs have no time for a cut-off answer.
                    if latency_ms > 0 {
                        acc.latencies.push(latency_ms as f64);
                        cat.latencies.push(latency_ms as f64);
                    }
                }
                "error" => {
                    acc.errors += 1;
                    cat.errors += 1;
                }
                _ => {}
            }
            let matched_eligible = matched_mode
                && row_benchmark_id.is_some()
                && run_status
                    .as_deref()
                    .map(|s| {
                        matches!(
                            s.trim().to_ascii_lowercase().as_str(),
                            "completed" | "partially_completed"
                        )
                    })
                    .unwrap_or(false)
                && task_validation_status
                    .as_deref()
                    .map(|s| s.trim().eq_ignore_ascii_case("validated"))
                    .unwrap_or(false);
            if let (true, Some(bid)) = (matched_eligible, row_benchmark_id) {
                let persisted_identity_hash = row_identity_hash
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                let has_config_evidence = row_execution_mode
                    .as_deref()
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false)
                    || row_context_hash
                        .as_deref()
                        .map(|s| !s.trim().is_empty())
                        .unwrap_or(false);
                if persisted_identity_hash.is_none() && !has_config_evidence {
                    if let Some(run_id) = row_run_id {
                        legacy_unidentified_runs.insert(run_id);
                    }
                    continue;
                }
                let parsed_identity = row_identity_json
                    .as_deref()
                    .and_then(|raw| serde_json::from_str::<ExperimentIdentity>(raw).ok());
                let identity = parsed_identity.unwrap_or_else(|| {
                    let execution_mode = row_execution_mode
                        .clone()
                        .map(|s| s.trim().to_ascii_lowercase())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "structured".to_string());
                    let max_output_tokens = row_max_output_tokens.unwrap_or(512);
                    let attempts_per_task = row_attempts_per_task.unwrap_or(1);
                    let full_context_hash = row_context_hash
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .or_else(|| {
                            row_system_context
                                .as_deref()
                                .filter(|ctx| !ctx.trim().is_empty())
                                .map(|ctx| compute_full_context_hash(Some(ctx)))
                        })
                        .unwrap_or_else(|| "baseline".to_string());
                    let context_condition = match row_system_context {
                        Some(ctx) if !ctx.trim().is_empty() => {
                            compute_context_condition(Some(&ctx))
                        }
                        _ => match row_context_hash
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            Some(hash) => context_condition_from_full_hash(hash),
                            None => row_run_id
                                .and_then(|id| ab_context_conditions.get(&id).cloned())
                                .unwrap_or_else(|| "baseline".to_string()),
                        },
                    };
                    ExperimentIdentity {
                        benchmark_id: bid,
                        benchmark_revision_hash: row_benchmark_revision_hash
                            .clone()
                            .unwrap_or_default(),
                        task_set_hash: row_task_set_hash.clone().unwrap_or_default(),
                        execution_mode,
                        max_output_tokens,
                        max_turns: row_max_turns.unwrap_or(0).max(0) as u32,
                        attempts_per_task,
                        context_condition,
                        full_context_hash,
                        verifier_version: row_verifier_version
                            .clone()
                            .map(|s| s.trim().to_string())
                            .filter(|s| !s.is_empty())
                            .unwrap_or_else(|| VERIFIER_VERSION.to_string()),
                    }
                });
                let identity_key =
                    persisted_identity_hash.unwrap_or_else(|| identity.identity_hash());
                let cell = matched_cells
                    .entry(model.clone())
                    .or_default()
                    .entry((task_id, identity_key))
                    .or_insert_with(|| MatchedCell {
                        identity: Some(identity.clone()),
                        ..Default::default()
                    });
                if cell.identity.is_none() {
                    cell.identity = Some(identity);
                }
                cell.cost += cost_usd;
                if latency_ms > 0 {
                    cell.latencies.push(latency_ms as f64);
                }
                match status.as_str() {
                    "passed" => cell.passed += 1,
                    "failed" => cell.failed += 1,
                    "error" => cell.errors += 1,
                    _ => {}
                }
            }
        }
    }
    let legacy_identity_caveat = if matched_mode && !legacy_unidentified_runs.is_empty() {
        Some(format!(
            "{} legacy run(s) without persisted experimental identity were excluded from matched comparison; switch to exploratory mode to view them.",
            legacy_unidentified_runs.len()
        ))
    } else {
        None
    };

    let suspect_tasks: Vec<SuspectTask> = suspect_accs
        .into_iter()
        .filter(|(_, acc)| {
            // Several models completed the task and none passed. Requests that
            // never completed say nothing about the task either way.
            acc.failed_models.len() >= 2 && acc.passed_models.is_empty()
        })
        .map(|(task_id, acc)| {
            let model_count = acc.models.len();
            SuspectTask {
                task_id,
                benchmark_id: acc.benchmark_id,
                task_title: acc.title,
                models_attempted: model_count as i64,
                models_passed: 0,
                verification_failures: acc.verification_failures,
                provider_errors: acc.provider_errors,
                warning: format!(
                    "0% pass rate across {model_count} models — verify prompt/answer key for harness bugs"
                ),
            }
        })
        .collect();

    let total_weight: f64 = weights.iter().map(|w| w.weight).sum();
    let mut models: Vec<ModelLeaderboard> = Vec::new();
    if !matched_mode {
        for (model, acc) in accs {
            let category_breakdown: BTreeMap<String, CategoryMetrics> = acc
                .categories
                .iter()
                .map(|(k, v)| (k.clone(), v.finish()))
                .collect();
            let mut weighted_sum = 0.0f64;
            let mut covered_weight = 0.0f64;
            let mut missing = Vec::new();
            if !weights.is_empty() {
                for w in &weights {
                    if let Some(cat) = category_breakdown.get(&w.category) {
                        if cat.attempts > 0 {
                            weighted_sum += w.weight * cat.pass_rate;
                            covered_weight += w.weight;
                            continue;
                        }
                    }
                    missing.push(w.category.clone());
                }
            }
            let weighted_pass_rate = if weights.is_empty() {
                None
            } else {
                Some(weighted_sum)
            };
            let weighted_coverage = if weights.is_empty() || total_weight <= 0.0 {
                None
            } else {
                Some(covered_weight / total_weight)
            };
            let pass_rate = if acc.attempts > 0 {
                acc.passed as f64 / acc.attempts as f64
            } else {
                0.0
            };
            let cost_per_pass = if acc.passed > 0 {
                Some(acc.cost / acc.passed as f64)
            } else {
                None
            };
            let median_latency_ms = if acc.attempts > 0 {
                median(&acc.latencies)
            } else {
                None
            };
            let provider_error_rate = if acc.attempts > 0 {
                acc.errors as f64 / acc.attempts as f64
            } else {
                0.0
            };
            models.push(ModelLeaderboard {
                open_weight: is_open_weight_model(&model),
                model,
                attempts: acc.attempts,
                passed: acc.passed,
                failed: acc.failed,
                errors: acc.errors,
                tasks_evaluated: acc.tasks.len() as i64,
                pass_rate,
                median_latency_ms,
                total_cost_usd: acc.cost,
                cost_per_pass,
                weighted_pass_rate,
                weighted_coverage,
                missing_categories: missing,
                category_breakdown,
                provider_error_rate,
            });
        }
        models.sort_by(|a, b| {
            b.pass_rate
                .partial_cmp(&a.pass_rate)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    b.weighted_pass_rate
                        .unwrap_or(-1.0)
                        .partial_cmp(&a.weighted_pass_rate.unwrap_or(-1.0))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.model.cmp(&b.model))
        });
    }

    let (
        matched_models,
        recommendations,
        matched_caveat,
        matched_tasks,
        escalation_simulation,
        matched_notes,
    ) = if matched_mode {
        matched_analysis(matched_cells)
    } else {
        (
            Vec::new(),
            Recommendations {
                best_quality: choose_best_quality(&models),
                best_value: choose_best_value(&models),
                lowest_latency: choose_lowest_latency(&models),
                open_weight_best: choose_open_weight_best(&models),
                daily_driver: None,
                escalation_model: None,
            },
            None,
            None,
            None,
            Vec::new(),
        )
    };
    if matched_mode {
        models = matched_models;
    }
    let selected_recommendation = objective_norm.as_deref().and_then(|obj| match obj {
        "best_quality" => recommendations.best_quality.clone(),
        "best_value" => recommendations.best_value.clone(),
        "lowest_latency" => recommendations.lowest_latency.clone(),
        "open_weight_best" => recommendations.open_weight_best.clone(),
        _ => None,
    });
    let mut notes = vec![
        "Pass rate counts passed attempts divided by all recorded attempts; provider errors count as non-passed. An answer that reached the token limit, or an agent that reached the time limit, counts as failed.".to_string(),
        "Workload-weighted pass rate is sum(w_c * pass_rate(m,c)) over observed task categories. Missing categories are reported in missing_categories and are not silently renormalized.".to_string(),
        "Recommendations are emitted only when evidence exists; open_weight detection uses model-label heuristics.".to_string(),
    ];
    if let Some(ref caveat) = legacy_identity_caveat {
        notes.push(caveat.clone());
    }
    if matched_mode {
        notes.push(
            "Matched mode: displayed model rows, comparative recommendations, and the escalation \
             simulation all use only the shared task intersection under identical persisted \
             experimental identity (benchmark_id + task_id + identity_hash covering task set, \
             execution mode, max_output_tokens, max_turns, attempts_per_task, full context hash, \
             benchmark revision, and verifier version) across completed or partially_completed \
             runs on validated tasks; incomplete, cancelled, provider-failure, draft-task, and \
             legacy unidentified runs are excluded. Provider errors are excluded from \
             test-failure counts and reported separately as provider_error_rate."
                .to_string(),
        );
    }
    for note in matched_notes {
        notes.push(note);
    }
    if !suspect_tasks.is_empty() {
        notes.push(format!(
            "{} task(s) have a 0% pass rate across multiple models with no provider errors; \
             verify prompt/answer key for harness bugs.",
            suspect_tasks.len()
        ));
    }
    if weights.is_empty() {
        notes.push("No observed task categories in tasks table; workload-weighted pass rate is unavailable.".to_string());
    }
    if models.is_empty() {
        notes.push(
            "No arena results matched the filter; no model recommendations are available."
                .to_string(),
        );
    }
    if let Some(ref obj) = objective_norm {
        if selected_recommendation.is_none() {
            notes.push(format!(
                "Objective '{}' has insufficient evidence for a recommendation.",
                obj
            ));
        }
    }
    let mut caveats = Vec::new();
    if let Some(ref caveat) = legacy_identity_caveat {
        caveats.push(caveat.clone());
    }
    if let Some(ref caveat) = matched_caveat {
        if !caveats.contains(caveat) {
            caveats.push(caveat.clone());
        }
    }
    Ok(LeaderboardResponse {
        benchmark_id,
        workload_total_tasks: workload_total,
        workload_weights: weights,
        models,
        recommendations,
        objective: objective_norm,
        selected_recommendation,
        notes,
        mode: mode_norm,
        matched_caveat,
        matched_tasks,
        escalation_simulation,
        suspect_tasks,
        caveats,
    })
}

/// Output of matched-mode analysis: recommendations restricted to the shared
/// task intersection, an optional caveat, the matched task ids, the escalation
/// policy simulation, and analysis notes.
type MatchedAnalysisOutput = (
    Vec<ModelLeaderboard>,
    Recommendations,
    Option<String>,
    Option<Vec<i64>>,
    Option<EscalationSimulation>,
    Vec<String>,
);

/// Build matched-mode recommendations restricted to the shared task
/// intersection across all compared models, plus the escalation policy
/// simulation. Returns an all-`None` recommendation set with an explicit
/// `matched_caveat` when fewer than 2 models share at least one matched task.
fn matched_analysis(
    matched_cells: BTreeMap<String, BTreeMap<MatchedKey, MatchedCell>>,
) -> MatchedAnalysisOutput {
    let compared_models: Vec<String> = matched_cells.keys().cloned().collect();
    let mut notes: Vec<String> = Vec::new();
    // Configuration-mismatch detection: models that share a
    // (benchmark_id, task_id) but ran under different experimental identities
    // are never blended; the differing dimension is reported explicitly.
    let (mismatched_task_count, mismatch_descriptions) = configuration_mismatches(&matched_cells);
    let mismatch_summary = if mismatched_task_count > 0 {
        Some(format!(
            "Experimental configuration mismatch: models share {} task(s) but ran under \
             different configurations ({}); those task cells are not matched or blended.",
            mismatched_task_count,
            mismatch_descriptions.join("; ")
        ))
    } else {
        None
    };
    // Shared task intersection: task keys where EVERY compared model has at
    // least one pass/fail test outcome (provider errors are not outcomes).
    let matched_keys: BTreeSet<MatchedKey> = if compared_models.len() >= 2 {
        let mut keys: BTreeSet<MatchedKey> = matched_cells[&compared_models[0]]
            .iter()
            .filter(|(_, cell)| cell.has_test_outcome())
            .map(|(key, _)| key.clone())
            .collect();
        for model in &compared_models[1..] {
            let model_keys: BTreeSet<MatchedKey> = matched_cells[model]
                .iter()
                .filter(|(_, cell)| cell.has_test_outcome())
                .map(|(key, _)| key.clone())
                .collect();
            keys.retain(|key| model_keys.contains(key));
        }
        keys
    } else {
        BTreeSet::new()
    };
    let mut matched_task_ids: Vec<i64> = matched_keys.iter().map(|key| key.0).collect();
    matched_task_ids.sort_unstable();
    matched_task_ids.dedup();

    if compared_models.len() < 2 || matched_keys.is_empty() {
        let caveat = if compared_models.len() < 2 {
            format!(
                "Matched mode requires at least 2 compared models with recorded results \
                 (found {}); comparative recommendations are withheld.",
                compared_models.len()
            )
        } else if let Some(ref mismatch) = mismatch_summary {
            format!(
                "Matched mode withheld comparative recommendations: configuration mismatch \
                 across compared models. {mismatch} Comparative recommendations are withheld \
                 to avoid misleading comparisons of incomparable experimental configurations \
                 (for example different max_output_tokens or context_condition settings)."
            )
        } else {
            format!(
                "Compared models ({}) share no matched tasks (identical benchmark_id + task_id \
                 + execution_mode + max_output_tokens + attempts_per_task + context_condition \
                 with pass/fail outcomes); comparative recommendations are withheld to avoid \
                 misleading easy-vs-hard workload comparisons.",
                compared_models.join(", ")
            )
        };
        notes.push(caveat.clone());
        return (
            Vec::new(),
            Recommendations::default(),
            Some(caveat),
            Some(matched_task_ids),
            None,
            notes,
        );
    }

    // Per-model rows restricted to matched tasks. Errors are reported via
    // provider_error_rate and never counted as test failures.
    let mut matched_rows: Vec<ModelLeaderboard> = Vec::new();
    for model in &compared_models {
        let mut passed = 0i64;
        let mut failed = 0i64;
        let mut errors = 0i64;
        let mut latencies: Vec<f64> = Vec::new();
        let mut cost = 0.0f64;
        let mut tasks = 0i64;
        for (key, cell) in matched_cells[model].iter() {
            if !matched_keys.contains(key) {
                continue;
            }
            tasks += 1;
            passed += cell.passed;
            failed += cell.failed;
            errors += cell.errors;
            latencies.extend(cell.latencies.iter().copied());
            cost += cell.cost;
        }
        if tasks == 0 {
            continue;
        }
        let attempts = passed + failed;
        let total_attempts = attempts + errors;
        matched_rows.push(ModelLeaderboard {
            open_weight: is_open_weight_model(model),
            model: model.clone(),
            attempts,
            passed,
            failed,
            errors,
            tasks_evaluated: tasks,
            pass_rate: if attempts > 0 {
                passed as f64 / attempts as f64
            } else {
                0.0
            },
            median_latency_ms: if attempts > 0 {
                median(&latencies)
            } else {
                None
            },
            total_cost_usd: cost,
            cost_per_pass: if passed > 0 {
                Some(cost / passed as f64)
            } else {
                None
            },
            weighted_pass_rate: None,
            weighted_coverage: None,
            missing_categories: Vec::new(),
            category_breakdown: BTreeMap::new(),
            provider_error_rate: if total_attempts > 0 {
                errors as f64 / total_attempts as f64
            } else {
                0.0
            },
        });
    }
    matched_rows.sort_by(|a, b| {
        b.pass_rate
            .partial_cmp(&a.pass_rate)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                a.provider_error_rate
                    .partial_cmp(&b.provider_error_rate)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| {
                b.weighted_pass_rate
                    .unwrap_or(-1.0)
                    .partial_cmp(&a.weighted_pass_rate.unwrap_or(-1.0))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| a.model.cmp(&b.model))
    });

    let simulation = build_escalation_simulation(&matched_cells, &compared_models, &matched_keys);
    let mut daily_driver = None;
    let mut escalation_model_rec = None;
    if let Some(ref sim) = simulation {
        if let Some(driver) = matched_rows
            .iter()
            .find(|m| m.model == sim.daily_driver_model)
        {
            daily_driver = Some(recommendation(
                driver,
                "daily_driver",
                format!(
                    "Cheapest daily driver on {} matched task(s); escalate only the task(s) it failed.",
                    matched_rows
                        .iter()
                        .find(|m| m.model == sim.daily_driver_model)
                        .map(|m| m.tasks_evaluated)
                        .unwrap_or(0)
                ),
            ));
        }
        if let Some(frontier) = matched_rows
            .iter()
            .find(|m| m.model == sim.escalation_model)
        {
            escalation_model_rec = Some(recommendation(
                frontier,
                "escalation_model",
                format!(
                    "Strongest model on the matched intersection ({:.1}% pass rate); used only for escalated task(s).",
                    frontier.pass_rate * 100.0
                ),
            ));
        }
        // Without a saving there is no policy to suggest.
        if sim.estimated_cost_reduction_pct > 0.0 {
            notes.push(format!(
                "Escalation simulation on {} matched task(s): always-frontier cost ${:.6} vs simulated ${:.6} ({:.1}% cost reduction at {:.1}% simulated pass rate). {}",
                matched_task_ids.len(),
                sim.always_frontier_cost_usd,
                sim.simulated_cost_usd,
                sim.estimated_cost_reduction_pct,
                sim.simulated_pass_rate * 100.0,
                ESCALATION_SIMULATION_NOTE
            ));
        }
    }

    let recommendations = Recommendations {
        best_quality: choose_best_quality(&matched_rows),
        best_value: choose_best_value(&matched_rows),
        lowest_latency: choose_lowest_latency(&matched_rows),
        open_weight_best: choose_open_weight_best(&matched_rows),
        daily_driver,
        escalation_model: escalation_model_rec,
    };
    if let Some(ref mismatch) = mismatch_summary {
        notes.push(mismatch.clone());
    }
    notes.push(format!(
        "Matched task intersection across compared models: {} task(s).",
        matched_keys.len()
    ));
    (
        matched_rows,
        recommendations,
        None,
        Some(matched_task_ids),
        simulation,
        notes,
    )
}

/// Escalation policy simulation: run the cheaper daily driver first on every
/// matched task and escalate only the tasks it failed to the strongest
/// (frontier) model. Computed strictly from matched per-task pass/fail
/// outcomes; provider errors never count as task failures.
fn build_escalation_simulation(
    matched_cells: &BTreeMap<String, BTreeMap<MatchedKey, MatchedCell>>,
    compared_models: &[String],
    matched_keys: &BTreeSet<MatchedKey>,
) -> Option<EscalationSimulation> {
    if compared_models.len() < 2 || matched_keys.is_empty() {
        return None;
    }
    let task_count = matched_keys.len() as f64;
    // Per-model per-task outcomes.
    let outcome = |model: &str| -> (usize, f64) {
        let mut passed_tasks = 0usize;
        let mut cost = 0.0;
        if let Some(cells) = matched_cells.get(model) {
            for key in matched_keys {
                if let Some(cell) = cells.get(key) {
                    if cell.task_passed() {
                        passed_tasks += 1;
                    }
                    cost += cell.cost;
                }
            }
        }
        (passed_tasks, cost)
    };
    let stats: Vec<(String, usize, f64)> = compared_models
        .iter()
        .map(|model| {
            let (passed_tasks, cost) = outcome(model);
            (model.clone(), passed_tasks, cost)
        })
        .collect();
    // Frontier: highest matched-task pass rate; ties -> lower cost -> name.
    let frontier: (String, usize, f64) = (*stats.iter().min_by(|a, b| {
        let a_rate = a.1 as f64 / task_count;
        let b_rate = b.1 as f64 / task_count;
        b_rate
            .partial_cmp(&a_rate)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.2.partial_cmp(&b.2).unwrap_or(std::cmp::Ordering::Equal))
            .then_with(|| a.0.cmp(&b.0))
    })?)
    .clone();
    let frontier_model = frontier.0.clone();
    let frontier_passed_tasks = frontier.1;
    let frontier_total_cost = frontier.2;
    // Daily driver: cheapest average cost per matched task among the other
    // compared models; ties -> higher pass rate -> name.
    let driver: (String, usize, f64) = (*stats
        .iter()
        .filter(|(model, _, _)| *model != frontier_model)
        .min_by(|a, b| {
            let a_avg = a.2 / task_count;
            let b_avg = b.2 / task_count;
            a_avg
                .partial_cmp(&b_avg)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.1.cmp(&a.1))
                .then_with(|| a.0.cmp(&b.0))
        })?)
    .clone();
    let driver_model = driver.0;

    let mut simulated_cost = 0.0f64;
    let mut simulated_passed = 0usize;
    for key in matched_keys {
        let driver_cell = matched_cells
            .get(&driver_model)
            .and_then(|cells| cells.get(key));
        let frontier_cell = matched_cells
            .get(&frontier_model)
            .and_then(|cells| cells.get(key));
        simulated_cost += driver_cell.map(|c| c.cost).unwrap_or(0.0);
        let driver_passed = driver_cell.map(|c| c.task_passed()).unwrap_or(false);
        if driver_passed {
            simulated_passed += 1;
        } else {
            // Escalate only the failed task to the frontier model.
            simulated_cost += frontier_cell.map(|c| c.cost).unwrap_or(0.0);
            if frontier_cell.map(|c| c.task_passed()).unwrap_or(false) {
                simulated_passed += 1;
            }
        }
    }
    let always_frontier_cost_usd = frontier_total_cost;
    let simulated_cost_usd = simulated_cost;
    let estimated_cost_reduction_pct = if always_frontier_cost_usd > 0.0 {
        ((always_frontier_cost_usd - simulated_cost_usd) / always_frontier_cost_usd) * 100.0
    } else {
        0.0
    };
    Some(EscalationSimulation {
        always_frontier_model: frontier_model.clone(),
        always_frontier_pass_rate: frontier_passed_tasks as f64 / task_count,
        always_frontier_cost_usd,
        daily_driver_model: driver_model,
        escalation_model: frontier_model,
        simulated_pass_rate: simulated_passed as f64 / task_count,
        simulated_cost_usd,
        estimated_cost_reduction_pct,
        matched_tasks: matched_keys.iter().map(|key| key.0).collect(),
        note: ESCALATION_SIMULATION_NOTE.to_string(),
    })
}

/// Detect tasks that compared models share (same `benchmark_id` + `task_id`)
/// but ran under different experimental identities. Returns the number of such
/// shared task cells and, per differing configuration dimension, a
/// human-readable description of each model's values (for example
/// `max_output_tokens: model-a=512, model-b=2048`).
fn configuration_mismatches(
    matched_cells: &BTreeMap<String, BTreeMap<MatchedKey, MatchedCell>>,
) -> (usize, Vec<String>) {
    type IdentityDimensionGetter = fn(&ExperimentIdentity) -> String;
    let dims: [(&'static str, IdentityDimensionGetter); 9] = [
        ("benchmark_revision_hash", |i: &ExperimentIdentity| {
            i.benchmark_revision_hash.clone()
        }),
        ("task_set_hash", |i: &ExperimentIdentity| {
            i.task_set_hash.clone()
        }),
        ("execution_mode", |i: &ExperimentIdentity| {
            i.execution_mode.clone()
        }),
        ("max_output_tokens", |i: &ExperimentIdentity| {
            i.max_output_tokens.to_string()
        }),
        ("max_turns", |i: &ExperimentIdentity| {
            i.max_turns.to_string()
        }),
        ("attempts_per_task", |i: &ExperimentIdentity| {
            i.attempts_per_task.to_string()
        }),
        ("context_condition", |i: &ExperimentIdentity| {
            i.context_condition.clone()
        }),
        ("full_context_hash", |i: &ExperimentIdentity| {
            i.full_context_hash.clone()
        }),
        ("verifier_version", |i: &ExperimentIdentity| {
            i.verifier_version.clone()
        }),
    ];
    // (benchmark_id, task_id) -> model -> distinct identities.
    let mut by_task: BTreeMap<(i64, i64), BTreeMap<String, BTreeSet<ExperimentIdentity>>> =
        BTreeMap::new();
    for (model, cells) in matched_cells {
        for ((task_id, _identity_hash), cell) in cells {
            let Some(identity) = cell.identity.as_ref() else {
                continue;
            };
            by_task
                .entry((identity.benchmark_id, *task_id))
                .or_default()
                .entry(model.clone())
                .or_default()
                .insert(identity.clone());
        }
    }
    let mut mismatched_tasks = 0usize;
    let mut dim_values: BTreeMap<&'static str, BTreeMap<String, BTreeSet<String>>> =
        BTreeMap::new();
    for (_, per_model) in by_task {
        if per_model.len() < 2 {
            continue;
        }
        let distinct: BTreeSet<ExperimentIdentity> =
            per_model.values().flatten().cloned().collect();
        if distinct.len() <= 1 {
            continue;
        }
        mismatched_tasks += 1;
        for (dim_name, getter) in dims {
            let per_model_signature: BTreeSet<String> = per_model
                .values()
                .map(|identities| {
                    let values: BTreeSet<String> = identities.iter().map(&getter).collect();
                    values.into_iter().collect::<Vec<_>>().join("|")
                })
                .collect();
            if per_model_signature.len() > 1 {
                let entry = dim_values.entry(dim_name).or_default();
                for (model, identities) in &per_model {
                    let values: BTreeSet<String> = identities.iter().map(&getter).collect();
                    entry.entry(model.clone()).or_default().extend(values);
                }
            }
        }
    }
    let descriptions: Vec<String> = dim_values
        .into_iter()
        .map(|(dim, per_model)| {
            let parts: Vec<String> = per_model
                .into_iter()
                .map(|(model, values)| {
                    format!(
                        "{model}={}",
                        values.into_iter().collect::<Vec<_>>().join("|")
                    )
                })
                .collect();
            format!("{dim}: {}", parts.join(", "))
        })
        .collect();
    (mismatched_tasks, descriptions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::benchmarks::builder::get_full_tasks;
    use crate::benchmarks::runner::{compute_task_set_hash, ensure_arena_identity_columns};
    use crate::benchmarks::schema::now_rfc3339;

    fn test_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../migrations/001_initial.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../../migrations/007_benchmarks_arena.sql"))
            .unwrap();
        conn
    }

    fn populate_run_identity(
        conn: &Connection,
        run_id: i64,
        benchmark_id: i64,
        attempts_per_task: i64,
        max_output_tokens: i64,
        execution_mode: &str,
        context: Option<&str>,
    ) {
        ensure_arena_identity_columns(conn).unwrap();
        let tasks = get_full_tasks(conn, benchmark_id).unwrap();
        let identity = ExperimentIdentity {
            benchmark_id,
            benchmark_revision_hash: format!("test-revision-{benchmark_id}"),
            task_set_hash: compute_task_set_hash(&tasks),
            execution_mode: execution_mode.to_string(),
            max_output_tokens,
            max_turns: 8,
            attempts_per_task,
            context_condition: compute_context_condition(context),
            full_context_hash: compute_full_context_hash(context),
            verifier_version: VERIFIER_VERSION.to_string(),
        };
        let identity_json = serde_json::to_string(&identity).unwrap();
        let identity_hash = identity.identity_hash();
        conn.execute(
            "UPDATE arena_runs SET execution_mode=?1, context_hash=?2,
                benchmark_revision_hash=?3, task_set_hash=?4, verifier_version=?5,
                max_turns=?6, identity_json=?7, identity_hash=?8
             WHERE id=?9",
            params![
                identity.execution_mode,
                identity.full_context_hash,
                identity.benchmark_revision_hash,
                identity.task_set_hash,
                identity.verifier_version,
                identity.max_turns as i64,
                identity_json,
                identity_hash,
                run_id
            ],
        )
        .unwrap();
    }

    fn seed(conn: &Connection) {
        let now = now_rfc3339();
        conn.execute(
            "INSERT INTO benchmarks (id,name,version,origin,created_at,updated_at) VALUES (1,'B','1','synthetic',?1,?1)",
            params![now],
        )
        .unwrap();
        for (id, category) in [(1, "feature_dev"), (2, "feature_dev"), (3, "bug_fix_debug")] {
            conn.execute(
                "INSERT INTO benchmark_tasks (id,benchmark_id,title,category,difficulty,origin,prompt,verification_type,verification_spec_json,reference_solution,validation_status,created_at)
                 VALUES (?1,1,?2,?3,'easy','synthetic','p','exact_match','{}','x','validated',?4)",
                params![id, format!("task{id}"), category, now],
            )
            .unwrap();
        }
        // Observed workload: 3 feature_dev tasks and 1 bug_fix_debug task.
        for (idx, cat) in ["feature_dev", "feature_dev", "feature_dev", "bug_fix_debug"]
            .iter()
            .enumerate()
        {
            conn.execute(
                "INSERT INTO tasks (id,title,objective,category,status,verification_coverage,created_at,updated_at)
                 VALUES (?1,?2,?3,?4,'inconclusive',0.0,?5,?5)",
                params![(idx + 1) as i64, "obs", "obs", cat, now],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO arena_runs (id,benchmark_id,status,models_json,attempts_per_task,concurrency,max_output_tokens,total_requests,completed_requests,estimated_cost_usd,created_at)
             VALUES (1,1,'completed','[\"model-a\",\"model-b\",\"deepseek-v4\"]',1,1,64,7,7,0.0,?1)",
            params![now],
        )
        .unwrap();
        let results = [
            (1, "model-a", "passed", 100, 0.02),
            (2, "model-a", "passed", 100, 0.02),
            (1, "model-b", "passed", 200, 0.01),
            (2, "model-b", "passed", 200, 0.01),
            (3, "model-b", "failed", 300, 0.01),
            (1, "deepseek-v4", "passed", 50, 0.001),
            (3, "deepseek-v4", "passed", 60, 0.001),
        ];
        for (idx, (task_id, model, status, latency, cost)) in results.iter().enumerate() {
            conn.execute(
                "INSERT INTO arena_results (run_id,task_id,model,attempt,status,verifier_output_json,latency_ms,cost_usd,created_at)
                 VALUES (1,?1,?2,1,?3,'{}',?4,?5,?6)",
                params![task_id, model, status, latency, cost, format!("{now}-{idx}")],
            )
            .unwrap();
        }
    }

    #[test]
    fn workload_weighted_pass_rate_reports_missing_categories_without_renormalizing() {
        let conn = test_db();
        seed(&conn);
        let lb = get_leaderboard_with_mode(
            &conn,
            Some(1),
            Some("best_quality"),
            LEADERBOARD_MODE_EXPLORATORY,
        )
        .unwrap();
        assert_eq!(lb.workload_total_tasks, 4);
        let feature = lb
            .workload_weights
            .iter()
            .find(|w| w.category == "feature_dev")
            .unwrap();
        assert!((feature.weight - 0.75).abs() < 1e-9);
        let model_a = lb.models.iter().find(|m| m.model == "model-a").unwrap();
        assert_eq!(
            model_a.missing_categories,
            vec!["bug_fix_debug".to_string()]
        );
        assert!((model_a.weighted_pass_rate.unwrap() - 0.75).abs() < 1e-9);
        assert!((model_a.weighted_coverage.unwrap() - 0.75).abs() < 1e-9);
        assert!((model_a.cost_per_pass.unwrap() - 0.02).abs() < 1e-9);
        let model_b = lb.models.iter().find(|m| m.model == "model-b").unwrap();
        assert!(model_b.missing_categories.is_empty());
        assert!((model_b.pass_rate - 2.0 / 3.0).abs() < 1e-9);
        assert!((model_b.weighted_pass_rate.unwrap() - 0.75).abs() < 1e-9);
        assert!((model_b.weighted_coverage.unwrap() - 1.0).abs() < 1e-9);
        let c = lb.models.iter().find(|m| m.model == "deepseek-v4").unwrap();
        assert!(c.open_weight);
        assert!((c.weighted_pass_rate.unwrap() - 1.0).abs() < 1e-9);
        assert!(lb.recommendations.best_quality.is_some());
        assert_eq!(
            lb.selected_recommendation.as_ref().unwrap().model,
            "deepseek-v4"
        );
        assert!(lb.recommendations.best_value.is_some());
        assert!(lb.recommendations.lowest_latency.is_some());
        assert_eq!(
            lb.recommendations.open_weight_best.as_ref().unwrap().model,
            "deepseek-v4"
        );
    }

    #[test]
    fn workload_categories_normalize_overlapping_aliases() {
        let conn = test_db();
        let now = now_rfc3339();
        for (idx, category) in [
            "bug_fix_debug",
            "bug_fixing",
            "refactor",
            "refactoring",
            "feature_dev",
            "testing",
        ]
        .iter()
        .enumerate()
        {
            conn.execute(
                "INSERT INTO tasks (id,title,objective,category,status,verification_coverage,created_at,updated_at)
                 VALUES (?1,'obs','obs',?2,'inconclusive',0.0,?3,?3)",
                params![(idx + 1) as i64, category, now],
            )
            .unwrap();
        }
        let (weights, total) = load_workload_weights(&conn).unwrap();
        assert_eq!(total, 6);
        let categories: Vec<&str> = weights.iter().map(|w| w.category.as_str()).collect();
        assert_eq!(
            categories,
            vec!["bug_fix_debug", "refactor", "feature_dev", "testing"]
        );
        let bug = weights
            .iter()
            .find(|w| w.category == "bug_fix_debug")
            .unwrap();
        assert_eq!(bug.observed_tasks, 2);
        assert!((bug.weight - 2.0 / 6.0).abs() < 1e-9);
        let refactor = weights.iter().find(|w| w.category == "refactor").unwrap();
        assert_eq!(refactor.observed_tasks, 2);
        assert!((refactor.weight - 2.0 / 6.0).abs() < 1e-9);
    }

    #[test]
    fn recommendations_are_none_without_evidence() {
        let conn = test_db();
        let lb = get_leaderboard_with_mode(
            &conn,
            None,
            Some("best_value"),
            LEADERBOARD_MODE_EXPLORATORY,
        )
        .unwrap();
        assert!(lb.models.is_empty());
        assert!(lb.recommendations.best_quality.is_none());
        assert!(lb.recommendations.best_value.is_none());
        assert!(lb.recommendations.lowest_latency.is_none());
        assert!(lb.recommendations.open_weight_best.is_none());
        assert!(lb.selected_recommendation.is_none());
        assert!(get_leaderboard_with_mode(
            &conn,
            None,
            Some("bad-objective"),
            LEADERBOARD_MODE_EXPLORATORY
        )
        .is_err());
    }

    #[test]
    fn errors_count_as_non_passed_and_cost_per_pass_requires_passes() {
        let conn = test_db();
        let now = now_rfc3339();
        conn.execute(
            "INSERT INTO benchmarks (id,name,version,origin,created_at,updated_at) VALUES (1,'B','1','synthetic',?1,?1)",
            params![now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO benchmark_tasks (id,benchmark_id,title,category,origin,prompt,verification_type,verification_spec_json,created_at)
             VALUES (1,1,'t','feature_dev','synthetic','p','exact_match','{}',?1)",
            params![now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO arena_runs (id,benchmark_id,status,models_json,created_at) VALUES (1,1,'completed','[\"m\"]',?1)",
            params![now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO arena_results (run_id,task_id,model,attempt,status,verifier_output_json,latency_ms,cost_usd,created_at)
             VALUES (1,1,'m',1,'error','{}',0,0.0,?1)",
            params![now],
        )
        .unwrap();
        let lb =
            get_leaderboard_with_mode(&conn, Some(1), None, LEADERBOARD_MODE_EXPLORATORY).unwrap();
        let m = &lb.models[0];
        assert_eq!(m.attempts, 1);
        assert_eq!(m.errors, 1);
        assert_eq!(m.pass_rate, 0.0);
        assert!(m.cost_per_pass.is_none());
        assert!((m.provider_error_rate - 1.0).abs() < 1e-9);
        assert!(lb.recommendations.best_value.is_none());
        // Default mode is exploratory for backward compatibility.
        assert_eq!(lb.mode, "exploratory");
        assert!(get_leaderboard_with_mode(&conn, Some(1), None, "bad-mode").is_err());
    }

    fn seed_benchmark(
        conn: &Connection,
        benchmark_id: i64,
        task_ids: &[i64],
        run_id: i64,
        models_json: &str,
        results: &[(i64, &str, &str, i64, f64)],
    ) {
        let now = now_rfc3339();
        conn.execute(
            "INSERT INTO benchmarks (id,name,version,origin,created_at,updated_at)
             VALUES (?1,?2,'1','synthetic',?3,?3)",
            params![benchmark_id, format!("bench{benchmark_id}"), now],
        )
        .unwrap();
        for task_id in task_ids {
            conn.execute(
                "INSERT INTO benchmark_tasks (id,benchmark_id,title,category,origin,prompt,verification_type,verification_spec_json,validation_status,created_at)
                 VALUES (?1,?2,?3,'feature_dev','synthetic','p','exact_match','{}','validated',?4)",
                params![task_id, benchmark_id, format!("task{task_id}"), now],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO arena_runs (id,benchmark_id,status,models_json,created_at)
             VALUES (?1,?2,'completed',?3,?4)",
            params![run_id, benchmark_id, models_json, now],
        )
        .unwrap();
        populate_run_identity(conn, run_id, benchmark_id, 1, 512, "structured", None);
        for (idx, (task_id, model, status, latency, cost)) in results.iter().enumerate() {
            conn.execute(
                "INSERT INTO arena_results (run_id,task_id,model,attempt,status,verifier_output_json,latency_ms,cost_usd,created_at)
                 VALUES (?1,?2,?3,?4,?5,'{}',?6,?7,?8)",
                params![
                    run_id,
                    task_id,
                    model,
                    (idx as i64) + 1,
                    status,
                    latency,
                    cost,
                    format!("{now}-{idx}")
                ],
            )
            .unwrap();
        }
    }

    #[test]
    fn matched_mode_withholds_recommendations_for_unmatched_easy_vs_hard_models() {
        let conn = test_db();
        // easy-model passes only easy tasks; hard-model fails only hard tasks.
        // The two models share no task, so any comparison is misleading.
        seed_benchmark(
            &conn,
            2,
            &[21, 22, 31, 32],
            2,
            r#"["easy-model","hard-model"]"#,
            &[
                (21, "easy-model", "passed", 100, 0.01),
                (22, "easy-model", "passed", 100, 0.01),
                (31, "hard-model", "failed", 900, 0.50),
                (32, "hard-model", "failed", 900, 0.50),
            ],
        );
        // Exploratory mode (historical behavior) would crown easy-model.
        let exploratory = get_leaderboard_with_mode(&conn, Some(2), None, "exploratory").unwrap();
        assert_eq!(exploratory.mode, "exploratory");
        assert_eq!(
            exploratory
                .recommendations
                .best_quality
                .as_ref()
                .unwrap()
                .model,
            "easy-model"
        );
        assert!(exploratory.matched_caveat.is_none());

        // Matched mode withholds all recommendations with an explicit caveat.
        let matched = get_leaderboard_with_mode(&conn, Some(2), None, "matched").unwrap();
        assert_eq!(matched.mode, "matched");
        assert!(matched.recommendations.best_quality.is_none());
        assert!(matched.recommendations.best_value.is_none());
        assert!(matched.recommendations.lowest_latency.is_none());
        assert!(matched.recommendations.open_weight_best.is_none());
        assert!(matched.recommendations.daily_driver.is_none());
        assert!(matched.recommendations.escalation_model.is_none());
        assert!(matched.selected_recommendation.is_none());
        assert!(matched.escalation_simulation.is_none());
        assert_eq!(matched.matched_tasks.as_deref().map(|v| v.len()), Some(0));
        let caveat = matched.matched_caveat.as_deref().unwrap();
        assert!(caveat.contains("share no matched tasks"), "{caveat}");
        assert!(caveat.contains("easy-model"), "{caveat}");
    }

    #[test]
    fn matched_mode_withholds_recommendations_when_only_one_model_has_results() {
        let conn = test_db();
        seed_benchmark(
            &conn,
            4,
            &[41, 42],
            4,
            r#"["solo-model"]"#,
            &[
                (41, "solo-model", "passed", 100, 0.01),
                (42, "solo-model", "passed", 100, 0.01),
            ],
        );
        let matched = get_leaderboard_with_mode(&conn, Some(4), None, "matched").unwrap();
        assert!(matched.recommendations.best_quality.is_none());
        let caveat = matched.matched_caveat.as_deref().unwrap();
        assert!(caveat.contains("at least 2 compared models"), "{caveat}");
    }

    #[test]
    fn matched_mode_escalation_simulation_computes_exact_cost_savings() {
        let conn = test_db();
        // Two shared matched tasks. cheap-model passes one, frontier-model
        // passes both (plus one provider error that must not count as a test
        // failure).
        seed_benchmark(
            &conn,
            3,
            &[41, 42],
            3,
            r#"["cheap-model","frontier-model"]"#,
            &[
                (41, "cheap-model", "passed", 100, 1.0),
                (42, "cheap-model", "failed", 100, 1.0),
                (41, "frontier-model", "error", 0, 0.0),
                (41, "frontier-model", "passed", 500, 4.0),
                (42, "frontier-model", "passed", 500, 4.0),
            ],
        );
        let lb = get_leaderboard_with_mode(&conn, Some(3), None, "matched").unwrap();
        assert_eq!(lb.mode, "matched");
        assert!(lb.matched_caveat.is_none());
        assert_eq!(lb.matched_tasks.as_deref(), Some([41i64, 42i64].as_slice()));

        let sim = lb.escalation_simulation.as_ref().unwrap();
        assert_eq!(sim.always_frontier_model, "frontier-model");
        assert!((sim.always_frontier_pass_rate - 1.0).abs() < 1e-9);
        assert!((sim.always_frontier_cost_usd - 8.0).abs() < 1e-9);
        assert_eq!(sim.daily_driver_model, "cheap-model");
        assert_eq!(sim.escalation_model, "frontier-model");
        // Driver runs both tasks ($2.00), escalates only the task it failed
        // ($4.00) -> $6.00 total and a 25% cost reduction at 100% pass rate.
        assert!((sim.simulated_pass_rate - 1.0).abs() < 1e-9);
        assert!((sim.simulated_cost_usd - 6.0).abs() < 1e-9);
        assert!((sim.estimated_cost_reduction_pct - 25.0).abs() < 1e-9);
        assert_eq!(sim.matched_tasks, vec![41, 42]);

        // Matched recommendations come from the intersection only; the
        // frontier provider error is excluded from its test-failure count.
        assert_eq!(
            lb.recommendations.best_quality.as_ref().unwrap().model,
            "frontier-model"
        );
        assert!(lb
            .recommendations
            .best_quality
            .as_ref()
            .unwrap()
            .reason
            .contains("100.0%"));
        assert_eq!(
            lb.recommendations.daily_driver.as_ref().unwrap().model,
            "cheap-model"
        );
        assert_eq!(
            lb.recommendations.escalation_model.as_ref().unwrap().model,
            "frontier-model"
        );
        // Provider error rate is reported separately (1 error of 3 attempts).
        let frontier = lb
            .models
            .iter()
            .find(|m| m.model == "frontier-model")
            .unwrap();
        assert!((frontier.provider_error_rate - 1.0 / 3.0).abs() < 1e-9);
        assert_eq!(frontier.tasks_evaluated, 2);
        assert_eq!(frontier.attempts, 2);
        assert!(sim.note.contains("not live routed inference"));
        assert!(lb.notes.iter().any(|n| n.contains(
            "Retrospective hypothetical simulation on matched tasks; not live routed inference."
        )));
    }

    #[test]
    fn matched_mode_excludes_incomplete_and_draft_task_runs() {
        let conn = test_db();
        seed_benchmark(
            &conn,
            5,
            &[51, 52],
            5,
            r#"["model-a","model-b"]"#,
            &[
                (51, "model-a", "passed", 100, 0.1),
                (52, "model-a", "passed", 100, 0.1),
                (51, "model-b", "failed", 200, 0.2),
                (52, "model-b", "passed", 200, 0.2),
            ],
        );
        let now = now_rfc3339();
        // Incomplete/cancelled run with skewed results must not enter matched mode.
        conn.execute(
            "INSERT INTO arena_runs (id,benchmark_id,status,models_json,created_at)
             VALUES (6,5,'running','[\"model-a\",\"model-b\"]',?1)",
            params![now],
        )
        .unwrap();
        populate_run_identity(&conn, 6, 5, 1, 512, "structured", None);
        conn.execute(
            "INSERT INTO arena_results (run_id,task_id,model,attempt,status,verifier_output_json,latency_ms,cost_usd,created_at)
             VALUES (6,51,'model-a',2,'failed','{}',9999,99.0,?1)",
            params![now],
        )
        .unwrap();
        // Completed run over a draft task must also be excluded from matched mode.
        conn.execute(
            "INSERT INTO benchmark_tasks (id,benchmark_id,title,category,origin,prompt,verification_type,verification_spec_json,validation_status,created_at)
             VALUES (53,5,'draft-task','feature_dev','synthetic','p','exact_match','{}','draft',?1)",
            params![now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO arena_runs (id,benchmark_id,status,models_json,created_at)
             VALUES (7,5,'completed','[\"model-a\",\"model-b\"]',?1)",
            params![now],
        )
        .unwrap();
        populate_run_identity(&conn, 7, 5, 1, 512, "structured", None);
        conn.execute(
            "INSERT INTO arena_results (run_id,task_id,model,attempt,status,verifier_output_json,latency_ms,cost_usd,created_at)
             VALUES (7,53,'model-a',1,'passed','{}',100,99.0,?1)",
            params![now],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO arena_results (run_id,task_id,model,attempt,status,verifier_output_json,latency_ms,cost_usd,created_at)
             VALUES (7,53,'model-b',1,'failed','{}',100,99.0,?1)",
            params![now],
        )
        .unwrap();

        let matched = get_leaderboard_with_mode(&conn, Some(5), None, "matched").unwrap();
        assert_eq!(
            matched.matched_tasks.as_deref(),
            Some([51i64, 52i64].as_slice())
        );
        let model_a = matched
            .models
            .iter()
            .find(|m| m.model == "model-a")
            .unwrap();
        assert_eq!(model_a.attempts, 2);
        assert_eq!(model_a.passed, 2);
        assert_eq!(model_a.tasks_evaluated, 2);
        assert!((model_a.total_cost_usd - 0.2).abs() < 1e-9);
        let model_b = matched
            .models
            .iter()
            .find(|m| m.model == "model-b")
            .unwrap();
        assert_eq!(model_b.attempts, 2);
        assert_eq!(model_b.passed, 1);
        assert_eq!(model_b.tasks_evaluated, 2);
        assert!((model_b.total_cost_usd - 0.4).abs() < 1e-9);

        // Exploratory mode keeps unrestricted historical results.
        let exploratory = get_leaderboard_with_mode(&conn, Some(5), None, "exploratory").unwrap();
        let exploratory_a = exploratory
            .models
            .iter()
            .find(|m| m.model == "model-a")
            .unwrap();
        assert_eq!(exploratory_a.attempts, 4);
        assert!(exploratory_a.total_cost_usd > model_a.total_cost_usd);
    }

    #[test]
    fn matched_mode_displayed_models_match_exact_intersection_rows() {
        let conn = test_db();
        seed_benchmark(
            &conn,
            6,
            &[61, 62, 63],
            8,
            r#"["model-a","model-b"]"#,
            &[
                (61, "model-a", "passed", 100, 0.1),
                (62, "model-a", "passed", 100, 0.1),
                (61, "model-b", "passed", 200, 0.2),
                (62, "model-b", "failed", 200, 0.2),
                (63, "model-b", "passed", 200, 0.2),
            ],
        );
        let lb = get_leaderboard_with_mode(&conn, Some(6), None, "matched").unwrap();
        assert_eq!(lb.matched_tasks.as_deref(), Some([61i64, 62i64].as_slice()));
        let model_a = lb.models.iter().find(|m| m.model == "model-a").unwrap();
        assert_eq!(model_a.attempts, 2);
        assert_eq!(model_a.passed, 2);
        assert_eq!(model_a.tasks_evaluated, 2);
        assert!((model_a.pass_rate - 1.0).abs() < 1e-9);
        assert!((model_a.total_cost_usd - 0.2).abs() < 1e-9);
        let model_b = lb.models.iter().find(|m| m.model == "model-b").unwrap();
        assert_eq!(model_b.attempts, 2);
        assert_eq!(model_b.passed, 1);
        assert_eq!(model_b.failed, 1);
        assert_eq!(model_b.tasks_evaluated, 2);
        assert!((model_b.pass_rate - 0.5).abs() < 1e-9);
        assert!((model_b.total_cost_usd - 0.4).abs() < 1e-9);
        assert_eq!(
            lb.recommendations.best_quality.as_ref().unwrap().model,
            "model-a"
        );
        assert_eq!(
            lb.recommendations.best_quality.as_ref().unwrap().pass_rate,
            model_a.pass_rate
        );
    }

    #[test]
    fn matched_mode_escalation_requires_strict_task_pass_not_any_pass() {
        let conn = test_db();
        let mut results: Vec<(i64, &str, &str, i64, f64)> = Vec::new();
        results.push((71, "cheap-model", "passed", 100, 0.1));
        for _ in 0..9 {
            results.push((71, "cheap-model", "failed", 100, 0.1));
        }
        results.push((71, "frontier-model", "failed", 500, 1.0));
        seed_benchmark(
            &conn,
            7,
            &[71],
            9,
            r#"["cheap-model","frontier-model"]"#,
            &results,
        );
        let lb = get_leaderboard_with_mode(&conn, Some(7), None, "matched").unwrap();
        let cheap = lb.models.iter().find(|m| m.model == "cheap-model").unwrap();
        assert_eq!(cheap.attempts, 10);
        assert_eq!(cheap.passed, 1);
        assert!((cheap.pass_rate - 0.1).abs() < 1e-9);
        let sim = lb.escalation_simulation.as_ref().unwrap();
        // 1 pass in 10 attempts is not a reliable task pass; the simulation must
        // not treat cheap-model as having passed the task.
        assert!((sim.always_frontier_pass_rate - 0.0).abs() < 1e-9);
        assert!((sim.simulated_pass_rate - 0.0).abs() < 1e-9);
    }

    #[test]
    fn matched_mode_does_not_match_models_with_different_max_output_tokens() {
        let conn = test_db();
        let now = now_rfc3339();
        conn.execute(
            "INSERT INTO benchmarks (id,name,version,origin,created_at,updated_at)
             VALUES (8,'B','1','synthetic',?1,?1)",
            params![now],
        )
        .unwrap();
        for task_id in [81i64, 82i64] {
            conn.execute(
                "INSERT INTO benchmark_tasks (id,benchmark_id,title,category,origin,prompt,verification_type,verification_spec_json,validation_status,created_at)
                 VALUES (?1,8,?2,'feature_dev','synthetic','p','exact_match','{}','validated',?3)",
                params![task_id, format!("task{task_id}"), now],
            )
            .unwrap();
        }
        // Same benchmark and same tasks, but model-a ran with 512 max output
        // tokens and model-b ran with 2048. The two configurations must not be
        // blended into the same matched cell.
        conn.execute(
            "INSERT INTO arena_runs (id,benchmark_id,status,models_json,attempts_per_task,max_output_tokens,created_at)
             VALUES (81,8,'completed','[\"model-a\"]',1,512,?1)",
            params![now],
        )
        .unwrap();
        populate_run_identity(&conn, 81, 8, 1, 512, "structured", None);
        conn.execute(
            "INSERT INTO arena_runs (id,benchmark_id,status,models_json,attempts_per_task,max_output_tokens,created_at)
             VALUES (82,8,'completed','[\"model-b\"]',1,2048,?1)",
            params![now],
        )
        .unwrap();
        populate_run_identity(&conn, 82, 8, 1, 2048, "structured", None);
        let results = [
            (81, 81, "model-a", "passed", 0.1),
            (81, 82, "model-a", "passed", 0.1),
            (82, 81, "model-b", "passed", 0.2),
            (82, 82, "model-b", "failed", 0.2),
        ];
        for (idx, (run_id, task_id, model, status, cost)) in results.iter().enumerate() {
            conn.execute(
                "INSERT INTO arena_results (run_id,task_id,model,attempt,status,verifier_output_json,latency_ms,cost_usd,created_at)
                 VALUES (?1,?2,?3,1,?4,'{}',100,?5,?6)",
                params![run_id, task_id, model, status, cost, format!("{now}-{idx}")],
            )
            .unwrap();
        }
        let matched = get_leaderboard_with_mode(&conn, Some(8), None, "matched").unwrap();
        assert_eq!(matched.mode, "matched");
        assert!(matched.models.is_empty());
        assert!(matched.recommendations.best_quality.is_none());
        assert!(matched.recommendations.best_value.is_none());
        assert!(matched.recommendations.lowest_latency.is_none());
        assert!(matched.recommendations.daily_driver.is_none());
        assert!(matched.recommendations.escalation_model.is_none());
        assert!(matched.escalation_simulation.is_none());
        assert_eq!(matched.matched_tasks.as_deref().map(|v| v.len()), Some(0));
        let caveat = matched.matched_caveat.as_deref().unwrap();
        assert!(caveat.contains("configuration mismatch"), "{caveat}");
        assert!(caveat.contains("max_output_tokens"), "{caveat}");
        assert!(caveat.contains("model-a=512"), "{caveat}");
        assert!(caveat.contains("model-b=2048"), "{caveat}");
        assert!(matched
            .notes
            .iter()
            .any(|n| n.contains("max_output_tokens")));
    }

    #[test]
    fn leaderboard_never_recommends_zero_completed_call_model() {
        let conn = test_db();
        seed_benchmark(
            &conn,
            9,
            &[91, 92],
            9,
            r#"["model-a","zero-call"]"#,
            &[
                (91, "model-a", "passed", 100, 0.01),
                (92, "model-a", "passed", 100, 0.01),
                (91, "zero-call", "error", 0, 0.0),
                (92, "zero-call", "error", 0, 0.0),
            ],
        );
        let lb =
            get_leaderboard_with_mode(&conn, Some(9), None, LEADERBOARD_MODE_EXPLORATORY).unwrap();
        let zero = lb.models.iter().find(|m| m.model == "zero-call").unwrap();
        assert_eq!(zero.attempts, 2);
        assert_eq!(zero.passed + zero.failed, 0);
        assert!(zero.median_latency_ms.is_none());
        assert_eq!(
            lb.recommendations.best_quality.as_ref().unwrap().model,
            "model-a"
        );
        assert_eq!(
            lb.recommendations.lowest_latency.as_ref().unwrap().model,
            "model-a"
        );
        for rec in [
            lb.recommendations.best_quality.as_ref(),
            lb.recommendations.best_value.as_ref(),
            lb.recommendations.lowest_latency.as_ref(),
            lb.recommendations.open_weight_best.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            assert_ne!(rec.model, "zero-call");
        }
    }

    #[test]
    fn leaderboard_flags_zero_pass_multi_model_task_as_suspect() {
        let conn = test_db();
        seed_benchmark(
            &conn,
            11,
            &[111, 112, 113],
            11,
            r#"["model-a","model-b"]"#,
            &[
                (111, "model-a", "failed", 100, 0.01),
                (111, "model-b", "failed", 100, 0.01),
                (112, "model-a", "passed", 100, 0.01),
                (112, "model-b", "passed", 100, 0.01),
                (113, "model-a", "failed", 100, 0.01),
                (113, "model-b", "error", 0, 0.0),
            ],
        );
        let lb =
            get_leaderboard_with_mode(&conn, Some(11), None, LEADERBOARD_MODE_EXPLORATORY).unwrap();
        assert_eq!(lb.suspect_tasks.len(), 1);
        let suspect = &lb.suspect_tasks[0];
        assert_eq!(suspect.task_id, 111);
        assert_eq!(suspect.models_attempted, 2);
        assert_eq!(suspect.models_passed, 0);
        assert_eq!(suspect.verification_failures, 2);
        assert_eq!(suspect.provider_errors, 0);
        assert_eq!(
            suspect.warning,
            "0% pass rate across 2 models — verify prompt/answer key for harness bugs"
        );
        assert!(lb
            .notes
            .iter()
            .any(|n| n.contains("verify prompt/answer key for harness bugs")));
    }

    #[test]
    fn matched_mode_includes_partially_completed_run_results() {
        let conn = test_db();
        seed_benchmark(
            &conn,
            12,
            &[121, 122],
            12,
            r#"["model-a","model-b"]"#,
            &[
                (121, "model-a", "passed", 100, 0.1),
                (122, "model-a", "passed", 100, 0.1),
                (121, "model-b", "passed", 200, 0.2),
                (122, "model-b", "failed", 200, 0.2),
            ],
        );
        let now = now_rfc3339();
        conn.execute(
            "UPDATE arena_runs SET status='partially_completed' WHERE id=12",
            [],
        )
        .unwrap();
        // One provider error row must not remove the other valid task results.
        conn.execute(
            "INSERT INTO arena_results (run_id,task_id,model,attempt,status,verifier_output_json,latency_ms,cost_usd,created_at)
             VALUES (12,121,'model-b',99,'error','{}',0,0.0,?1)",
            params![now],
        )
        .unwrap();
        let lb = get_leaderboard_with_mode(&conn, Some(12), None, "matched").unwrap();
        assert_eq!(
            lb.matched_tasks.as_deref(),
            Some([121i64, 122i64].as_slice())
        );
        assert!(lb.matched_caveat.is_none());
        assert_eq!(lb.models.len(), 2);
        let model_a = lb.models.iter().find(|m| m.model == "model-a").unwrap();
        assert_eq!(model_a.attempts, 2);
        assert_eq!(model_a.passed, 2);
        let model_b = lb.models.iter().find(|m| m.model == "model-b").unwrap();
        assert_eq!(model_b.attempts, 2);
        assert_eq!(model_b.passed, 1);
        assert_eq!(model_b.failed, 1);
        assert_eq!(
            lb.recommendations.best_quality.as_ref().unwrap().model,
            "model-a"
        );
    }

    #[test]
    fn an_answer_that_was_cut_off_counts_as_failed() {
        let conn = test_db();
        seed_benchmark(
            &conn,
            13,
            &[131, 132],
            13,
            r#"["careful","talker"]"#,
            &[
                (131, "careful", "passed", 100, 0.1),
                (132, "careful", "passed", 100, 0.1),
                (131, "talker", "passed", 100, 0.1),
                (132, "talker", "error", 900, 0.4),
            ],
        );
        conn.execute(
            "UPDATE arena_results SET error_message='provider response truncated (finish_reason=length)' WHERE status='error'",
            [],
        )
        .unwrap();
        let lb = get_leaderboard_with_mode(&conn, Some(13), None, "matched").unwrap();
        let talker = lb.models.iter().find(|m| m.model == "talker").unwrap();
        assert_eq!((talker.passed, talker.failed, talker.errors), (1, 1, 0));
        conn.execute(
            "UPDATE arena_results SET error_message='the agent did not finish in 15 minutes' WHERE status='error'",
            [],
        )
        .unwrap();
        let lb = get_leaderboard_with_mode(&conn, Some(13), None, "matched").unwrap();
        let talker = lb.models.iter().find(|m| m.model == "talker").unwrap();
        assert_eq!((talker.failed, talker.errors), (1, 0));
        assert_eq!(
            lb.recommendations.best_quality.as_ref().unwrap().model,
            "careful"
        );
    }

    #[test]
    fn two_contexts_with_same_240_char_prefix_have_distinct_identity_hashes() {
        let conn = test_db();
        seed_benchmark(
            &conn,
            21,
            &[211, 212],
            2101,
            r#"["model-a"]"#,
            &[
                (211, "model-a", "passed", 100, 0.1),
                (212, "model-a", "passed", 100, 0.1),
            ],
        );
        let now = now_rfc3339();
        conn.execute(
            "INSERT INTO arena_runs (id,benchmark_id,status,models_json,created_at)
             VALUES (2102,21,'completed','[\"model-b\"]',?1)",
            params![now],
        )
        .unwrap();
        for (idx, task_id) in [211i64, 212].iter().enumerate() {
            conn.execute(
                "INSERT INTO arena_results (run_id,task_id,model,attempt,status,verifier_output_json,latency_ms,cost_usd,created_at)
                 VALUES (2102,?1,'model-b',1,'passed','{}',100,0.1,?2)",
                params![task_id, format!("{now}-{idx}")],
            )
            .unwrap();
        }
        let prefix = "p".repeat(240);
        let ctx_a = format!("{prefix}-alpha");
        let ctx_b = format!("{prefix}-beta");
        assert_eq!(&ctx_a[..240], &ctx_b[..240]);
        assert_ne!(
            compute_full_context_hash(Some(&ctx_a)),
            compute_full_context_hash(Some(&ctx_b))
        );
        assert_ne!(
            compute_context_condition(Some(&ctx_a)),
            compute_context_condition(Some(&ctx_b))
        );
        populate_run_identity(&conn, 2101, 21, 1, 512, "structured", Some(&ctx_a));
        populate_run_identity(&conn, 2102, 21, 1, 512, "structured", Some(&ctx_b));
        let hash_a: String = conn
            .query_row(
                "SELECT identity_hash FROM arena_runs WHERE id=2101",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let hash_b: String = conn
            .query_row(
                "SELECT identity_hash FROM arena_runs WHERE id=2102",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_ne!(hash_a, hash_b);
        let full_a: String = conn
            .query_row(
                "SELECT context_hash FROM arena_runs WHERE id=2101",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let full_b: String = conn
            .query_row(
                "SELECT context_hash FROM arena_runs WHERE id=2102",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_ne!(full_a, full_b);
        assert_eq!(full_a.len(), 64);

        let matched = get_leaderboard_with_mode(&conn, Some(21), None, "matched").unwrap();
        assert!(matched.models.is_empty());
        assert_eq!(matched.matched_tasks.as_deref().map(|v| v.len()), Some(0));
        let caveat = matched.matched_caveat.as_deref().unwrap();
        assert!(caveat.contains("configuration mismatch"), "{caveat}");
        assert!(caveat.contains("context_condition"), "{caveat}");
    }

    #[test]
    fn legacy_runs_without_persisted_identity_excluded_from_matched_but_visible_in_exploratory() {
        let conn = test_db();
        seed_benchmark(
            &conn,
            22,
            &[221, 222],
            2201,
            r#"["model-a","model-b"]"#,
            &[
                (221, "model-a", "passed", 100, 0.1),
                (222, "model-a", "passed", 100, 0.1),
                (221, "model-b", "passed", 200, 0.2),
                (222, "model-b", "failed", 200, 0.2),
            ],
        );
        // Simulate a legacy run: the row predates persisted experimental identity.
        conn.execute(
            "UPDATE arena_runs SET execution_mode=NULL, context_hash=NULL,
                benchmark_revision_hash=NULL, task_set_hash=NULL, verifier_version=NULL,
                max_turns=NULL, identity_json=NULL, identity_hash=NULL
             WHERE id=2201",
            [],
        )
        .unwrap();

        let matched = get_leaderboard_with_mode(&conn, Some(22), None, "matched").unwrap();
        assert!(matched.models.is_empty());
        assert_eq!(matched.matched_tasks.as_deref().map(|v| v.len()), Some(0));
        let expected_caveat = "1 legacy run(s) without persisted experimental identity were excluded from matched comparison; switch to exploratory mode to view them.";
        assert!(
            matched.caveats.iter().any(|c| c == expected_caveat),
            "{:?}",
            matched.caveats
        );
        assert!(matched.notes.iter().any(|n| n == expected_caveat));

        let exploratory =
            get_leaderboard_with_mode(&conn, Some(22), None, LEADERBOARD_MODE_EXPLORATORY).unwrap();
        assert_eq!(exploratory.models.len(), 2);
        let model_a = exploratory
            .models
            .iter()
            .find(|m| m.model == "model-a")
            .unwrap();
        assert_eq!(model_a.attempts, 2);
        assert_eq!(model_a.passed, 2);
    }
}
