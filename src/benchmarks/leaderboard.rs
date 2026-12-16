//! Personal leaderboard aggregation and objective recommendations.

use anyhow::{anyhow, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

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
}

fn normalize_category(raw: Option<&str>) -> String {
    raw.map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "uncategorized".to_string())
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

fn choose_best_quality(models: &[ModelLeaderboard]) -> Option<ModelRecommendation> {
    let mut candidates: Vec<&ModelLeaderboard> = models.iter().filter(|m| m.attempts > 0).collect();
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
        .filter(|m| m.attempts > 0 && m.median_latency_ms.is_some())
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
        .filter(|m| m.open_weight && m.attempts > 0)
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

pub fn get_leaderboard(
    conn: &Connection,
    benchmark_id: Option<i64>,
    objective: Option<&str>,
) -> Result<LeaderboardResponse> {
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
    if table_exists(conn, "arena_results") && table_exists(conn, "benchmark_tasks") {
        let mut stmt = conn.prepare(
            "SELECT r.model, r.status, r.task_id, t.category, r.latency_ms, r.cost_usd
             FROM arena_results r
             JOIN benchmark_tasks t ON t.id = r.task_id
             LEFT JOIN arena_runs ar ON ar.id = r.run_id
             WHERE r.status IN ('passed','failed','error')
               AND (?1 IS NULL OR ar.benchmark_id = ?1)",
        )?;
        let rows = stmt.query_map(params![benchmark_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, f64>(5)?,
            ))
        })?;
        for row in rows {
            let (model, status, task_id, category, latency_ms, cost_usd) = row?;
            let acc = accs.entry(model).or_default();
            let cat_key = normalize_category(category.as_deref());
            let cat = acc.categories.entry(cat_key).or_default();
            acc.attempts += 1;
            cat.attempts += 1;
            acc.tasks.insert(task_id);
            cat.tasks.insert(task_id);
            acc.latencies.push(latency_ms as f64);
            cat.latencies.push(latency_ms as f64);
            acc.cost += cost_usd;
            cat.cost += cost_usd;
            match status.as_str() {
                "passed" => {
                    acc.passed += 1;
                    cat.passed += 1;
                }
                "failed" => {
                    acc.failed += 1;
                    cat.failed += 1;
                }
                "error" => {
                    acc.errors += 1;
                    cat.errors += 1;
                }
                _ => {}
            }
        }
    }

    let total_weight: f64 = weights.iter().map(|w| w.weight).sum();
    let mut models: Vec<ModelLeaderboard> = Vec::new();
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

    let recommendations = Recommendations {
        best_quality: choose_best_quality(&models),
        best_value: choose_best_value(&models),
        lowest_latency: choose_lowest_latency(&models),
        open_weight_best: choose_open_weight_best(&models),
    };
    let selected_recommendation = objective_norm.as_deref().and_then(|obj| match obj {
        "best_quality" => recommendations.best_quality.clone(),
        "best_value" => recommendations.best_value.clone(),
        "lowest_latency" => recommendations.lowest_latency.clone(),
        "open_weight_best" => recommendations.open_weight_best.clone(),
        _ => None,
    });
    let mut notes = vec![
        "Pass rate counts passed attempts divided by all recorded attempts; provider errors count as non-passed.".to_string(),
        "Workload-weighted pass rate is sum(w_c * pass_rate(m,c)) over observed task categories. Missing categories are reported in missing_categories and are not silently renormalized.".to_string(),
        "Recommendations are emitted only when evidence exists; open_weight detection uses model-label heuristics.".to_string(),
    ];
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
    Ok(LeaderboardResponse {
        benchmark_id,
        workload_total_tasks: workload_total,
        workload_weights: weights,
        models,
        recommendations,
        objective: objective_norm,
        selected_recommendation,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::benchmarks::schema::now_rfc3339;

    fn test_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../migrations/001_initial.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../../migrations/007_benchmarks_arena.sql"))
            .unwrap();
        conn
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
                "INSERT INTO benchmark_tasks (id,benchmark_id,title,category,difficulty,origin,prompt,verification_type,verification_spec_json,reference_solution,created_at)
                 VALUES (?1,1,?2,?3,'easy','synthetic','p','exact_match','{}','x',?4)",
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
        let lb = get_leaderboard(&conn, Some(1), Some("best_quality")).unwrap();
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
    fn recommendations_are_none_without_evidence() {
        let conn = test_db();
        let lb = get_leaderboard(&conn, None, Some("best_value")).unwrap();
        assert!(lb.models.is_empty());
        assert!(lb.recommendations.best_quality.is_none());
        assert!(lb.recommendations.best_value.is_none());
        assert!(lb.recommendations.lowest_latency.is_none());
        assert!(lb.recommendations.open_weight_best.is_none());
        assert!(lb.selected_recommendation.is_none());
        assert!(get_leaderboard(&conn, None, Some("bad-objective")).is_err());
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
        let lb = get_leaderboard(&conn, Some(1), None).unwrap();
        let m = &lb.models[0];
        assert_eq!(m.attempts, 1);
        assert_eq!(m.errors, 1);
        assert_eq!(m.pass_rate, 0.0);
        assert!(m.cost_per_pass.is_none());
        assert!(lb.recommendations.best_value.is_none());
    }
}
