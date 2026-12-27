use anyhow::Result;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

use crate::remediation::schema::{
    push_unique, Candidate, Confidence, RecommendationCategory, RecommendationState,
};
use crate::remediation::{
    candidate_id, observation_period, table_columns_set, update_observation_bounds,
};

/// Strict compatibility key for output-budget comparisons. Every field except
/// `max_output_tokens` must match before runs can be compared.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct OutputBudgetGroupKey {
    pub benchmark_id: i64,
    pub benchmark_revision_hash: String,
    pub task_set_hash: String,
    pub requested_models: String,
    pub execution_mode: String,
    pub context_hash: String,
    pub verifier_version: String,
    pub attempts_per_task: i64,
}

impl OutputBudgetGroupKey {
    pub fn scope_key(&self) -> String {
        format!(
            "benchmark_id={};benchmark_revision_hash={};task_set_hash={};requested_models={};execution_mode={};context_hash={};verifier_version={};attempts_per_task={}",
            self.benchmark_id,
            self.benchmark_revision_hash,
            self.task_set_hash,
            self.requested_models,
            self.execution_mode,
            self.context_hash,
            self.verifier_version,
            self.attempts_per_task
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OutputBudgetMetrics {
    pub max_output_tokens: i64,
    pub scheduled_attempts: i64,
    pub evaluated_attempts: i64,
    pub correct_responses: i64,
    pub truncations: i64,
    pub other_provider_errors: i64,
    pub median_latency_ms: Option<f64>,
    pub known_cost_usd: Option<f64>,
    pub cost_coverage: f64,
    pub evaluation_coverage: f64,
    pub pass_rate: Option<f64>,
    /// Correct responses divided by scheduled attempts. This is the coverage
    /// rate used to pick the smallest budget that matched the best observation.
    pub coverage_rate: f64,
    #[serde(default)]
    pub run_ids: Vec<i64>,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct OutputBudgetGroup {
    pub key: OutputBudgetGroupKey,
    pub budgets: BTreeMap<i64, OutputBudgetMetrics>,
    pub result_models: BTreeSet<String>,
    pub observation_period: Option<String>,
    pub latest_observation_at: Option<String>,
}

struct RunMeta {
    id: i64,
    max_output_tokens: i64,
    total_requests: i64,
    key: OutputBudgetGroupKey,
    created_at: String,
    finished_at: String,
    started_at: String,
}

struct ResultRow {
    id: i64,
    run_id: i64,
    status: String,
    model: String,
    latency_ms: i64,
    cost_usd: f64,
    error_message: String,
    created_at: String,
}

#[derive(Default)]
struct BudgetAgg {
    scheduled_attempts: i64,
    evaluated_attempts: i64,
    correct_responses: i64,
    truncations: i64,
    other_provider_errors: i64,
    latencies: Vec<i64>,
    observed_rows: i64,
    known_cost_rows: i64,
    known_cost_sum: f64,
    run_ids: Vec<i64>,
    result_ids: Vec<i64>,
    truncated_result_ids: Vec<i64>,
}

struct GroupAgg {
    budgets: BTreeMap<i64, BudgetAgg>,
    result_models: BTreeSet<String>,
    first_ts: Option<String>,
    last_ts: Option<String>,
}

fn model_is_explicitly_free(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    m.contains(":free")
        || m.ends_with("-free")
        || m.ends_with("_free")
        || m.starts_with("free-")
        || m == "free"
}

fn canonical_models(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(trimmed)
    {
        let mut models: Vec<String> = items
            .into_iter()
            .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
            .filter(|s| !s.is_empty())
            .collect();
        models.sort();
        models.dedup();
        return serde_json::to_string(&models).unwrap_or_else(|_| trimmed.to_string());
    }
    if trimmed.is_empty() {
        "[]".to_string()
    } else {
        trimmed.to_string()
    }
}

fn median_f64(values: &[i64]) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted: Vec<f64> = values.iter().map(|v| *v as f64).collect();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) {
        Some((sorted[mid - 1] + sorted[mid]) / 2.0)
    } else {
        Some(sorted[mid])
    }
}

fn col_or(cols: &BTreeSet<String>, name: &str, fallback: &str) -> String {
    if cols.contains(name) {
        name.to_string()
    } else {
        fallback.to_string()
    }
}

/// Collect compatible output-budget groups from actual matched `arena_runs` +
/// `arena_results`. Optional identity columns are inspected dynamically so
/// older databases still work.
pub fn analyze_output_budgets(conn: &Connection) -> Result<Vec<OutputBudgetGroup>> {
    if !crate::adapters::table_exists(conn, "arena_runs")?
        || !crate::adapters::table_exists(conn, "arena_results")?
    {
        return Ok(Vec::new());
    }
    let run_cols = table_columns_set(conn, "arena_runs")?;
    let result_cols = table_columns_set(conn, "arena_results")?;
    if !run_cols.contains("id") || !result_cols.contains("id") {
        return Ok(Vec::new());
    }

    let max_tokens_expr = if run_cols.contains("max_output_tokens") {
        "COALESCE(max_output_tokens, 512)".to_string()
    } else {
        "512".to_string()
    };
    let total_requests_expr = if run_cols.contains("total_requests") {
        "COALESCE(total_requests, 0)".to_string()
    } else {
        "0".to_string()
    };
    let benchmark_expr = if run_cols.contains("benchmark_id") {
        "COALESCE(benchmark_id, 0)".to_string()
    } else {
        "0".to_string()
    };
    let revision_expr = if run_cols.contains("benchmark_revision_hash") {
        "COALESCE(benchmark_revision_hash, '')".to_string()
    } else {
        "''".to_string()
    };
    let task_set_expr = if run_cols.contains("task_set_hash") {
        "COALESCE(task_set_hash, '')".to_string()
    } else {
        "''".to_string()
    };
    let models_expr = if run_cols.contains("models_json") {
        "COALESCE(models_json, '[]')".to_string()
    } else {
        "'[]'".to_string()
    };
    let execution_mode_expr = if run_cols.contains("execution_mode") {
        "COALESCE(NULLIF(TRIM(execution_mode), ''), 'structured')".to_string()
    } else {
        "'structured'".to_string()
    };
    let context_hash_expr = if run_cols.contains("context_hash") {
        "COALESCE(context_hash, '')".to_string()
    } else {
        "''".to_string()
    };
    let verifier_expr = if run_cols.contains("verifier_version") {
        "COALESCE(NULLIF(TRIM(verifier_version), ''), 'v1')".to_string()
    } else {
        "'v1'".to_string()
    };
    let attempts_expr = if run_cols.contains("attempts_per_task") {
        "COALESCE(attempts_per_task, 1)".to_string()
    } else {
        "1".to_string()
    };
    let created_expr = col_or(&run_cols, "created_at", "''");
    let finished_expr = col_or(&run_cols, "finished_at", "''");
    let started_expr = col_or(&run_cols, "started_at", "''");

    let run_sql = format!(
        "SELECT id, {max_tokens_expr}, {total_requests_expr}, {benchmark_expr},
                {revision_expr}, {task_set_expr}, {models_expr}, {execution_mode_expr},
                {context_hash_expr}, {verifier_expr}, {attempts_expr},
                COALESCE({created_expr}, ''), COALESCE({finished_expr}, ''),
                COALESCE({started_expr}, '')
         FROM arena_runs ORDER BY id ASC"
    );
    let mut run_meta: BTreeMap<i64, RunMeta> = BTreeMap::new();
    {
        let mut stmt = conn.prepare(&run_sql)?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
                r.get::<_, String>(8)?,
                r.get::<_, String>(9)?,
                r.get::<_, i64>(10)?,
                r.get::<_, String>(11)?,
                r.get::<_, String>(12)?,
                r.get::<_, String>(13)?,
            ))
        })?;
        for row in rows {
            let (
                id,
                max_output_tokens,
                total_requests,
                benchmark_id,
                benchmark_revision_hash,
                task_set_hash,
                models_json,
                execution_mode,
                context_hash,
                verifier_version,
                attempts_per_task,
                created_at,
                finished_at,
                started_at,
            ) = row?;
            run_meta.insert(
                id,
                RunMeta {
                    id,
                    max_output_tokens,
                    total_requests,
                    key: OutputBudgetGroupKey {
                        benchmark_id,
                        benchmark_revision_hash: benchmark_revision_hash.trim().to_string(),
                        task_set_hash: task_set_hash.trim().to_string(),
                        requested_models: canonical_models(&models_json),
                        execution_mode: execution_mode.trim().to_string(),
                        context_hash: context_hash.trim().to_string(),
                        verifier_version: verifier_version.trim().to_string(),
                        attempts_per_task,
                    },
                    created_at,
                    finished_at,
                    started_at,
                },
            );
        }
    }
    if run_meta.is_empty() {
        return Ok(Vec::new());
    }

    let result_id_expr = "id".to_string();
    let result_run_expr = col_or(&result_cols, "run_id", "0");
    let result_status_expr = col_or(&result_cols, "status", "''");
    let result_model_expr = col_or(&result_cols, "model", "''");
    let result_latency_expr = if result_cols.contains("latency_ms") {
        "COALESCE(latency_ms, 0)".to_string()
    } else {
        "0".to_string()
    };
    let result_cost_expr = if result_cols.contains("cost_usd") {
        "COALESCE(cost_usd, 0.0)".to_string()
    } else {
        "0.0".to_string()
    };
    let result_error_expr = if result_cols.contains("error_message") {
        "COALESCE(error_message, '')".to_string()
    } else {
        "''".to_string()
    };
    let result_created_expr = col_or(&result_cols, "created_at", "''");
    let result_sql = format!(
        "SELECT {result_id_expr}, {result_run_expr}, COALESCE({result_status_expr}, ''),
                COALESCE({result_model_expr}, ''), {result_latency_expr}, {result_cost_expr},
                {result_error_expr}, COALESCE({result_created_expr}, '')
         FROM arena_results ORDER BY id ASC"
    );
    let mut results_by_run: BTreeMap<i64, Vec<ResultRow>> = BTreeMap::new();
    {
        let mut stmt = conn.prepare(&result_sql)?;
        let rows = stmt.query_map([], |r| {
            Ok(ResultRow {
                id: r.get(0)?,
                run_id: r.get(1)?,
                status: r.get(2)?,
                model: r.get(3)?,
                latency_ms: r.get(4)?,
                cost_usd: r.get(5)?,
                error_message: r.get(6)?,
                created_at: r.get(7)?,
            })
        })?;
        for row in rows {
            let row = row?;
            if run_meta.contains_key(&row.run_id) {
                results_by_run.entry(row.run_id).or_default().push(row);
            }
        }
    }

    let mut groups: BTreeMap<OutputBudgetGroupKey, GroupAgg> = BTreeMap::new();
    for (run_id, meta) in &run_meta {
        let Some(results) = results_by_run.get(run_id) else {
            continue;
        };
        if results.is_empty() {
            continue;
        }
        let group = groups.entry(meta.key.clone()).or_insert_with(|| GroupAgg {
            budgets: BTreeMap::new(),
            result_models: BTreeSet::new(),
            first_ts: None,
            last_ts: None,
        });
        update_observation_bounds(
            &mut group.first_ts,
            &mut group.last_ts,
            Some(&meta.created_at),
        );
        update_observation_bounds(
            &mut group.first_ts,
            &mut group.last_ts,
            Some(&meta.finished_at),
        );
        update_observation_bounds(
            &mut group.first_ts,
            &mut group.last_ts,
            Some(&meta.started_at),
        );

        let budget = group.budgets.entry(meta.max_output_tokens).or_default();
        if !budget.run_ids.contains(&meta.id) {
            budget.run_ids.push(meta.id);
        }
        let scheduled = if meta.total_requests > 0 {
            meta.total_requests
        } else {
            results.len() as i64
        };
        budget.scheduled_attempts += scheduled;

        for res in results {
            budget.observed_rows += 1;
            if budget.result_ids.len() < 128 {
                budget.result_ids.push(res.id);
            }
            update_observation_bounds(
                &mut group.first_ts,
                &mut group.last_ts,
                Some(&res.created_at),
            );
            let model = res.model.trim();
            if !model.is_empty() {
                group.result_models.insert(model.to_string());
            }
            let status = res.status.trim().to_ascii_lowercase();
            let error_lower = res.error_message.to_ascii_lowercase();
            let truncated =
                error_lower.contains("finish_reason=length") || error_lower.contains("truncated");
            match status.as_str() {
                "passed" => {
                    budget.evaluated_attempts += 1;
                    budget.correct_responses += 1;
                    budget.latencies.push(res.latency_ms);
                    if truncated {
                        budget.truncations += 1;
                        budget.truncated_result_ids.push(res.id);
                    }
                }
                "failed" => {
                    budget.evaluated_attempts += 1;
                    budget.latencies.push(res.latency_ms);
                    if truncated {
                        budget.truncations += 1;
                        budget.truncated_result_ids.push(res.id);
                    }
                }
                "error" => {
                    if truncated {
                        budget.truncations += 1;
                        budget.truncated_result_ids.push(res.id);
                    } else {
                        budget.other_provider_errors += 1;
                    }
                }
                _ => {
                    if truncated {
                        budget.truncations += 1;
                        budget.truncated_result_ids.push(res.id);
                    }
                }
            }
            let known_cost =
                res.cost_usd.is_finite() && (res.cost_usd > 0.0 || model_is_explicitly_free(model));
            if known_cost {
                budget.known_cost_rows += 1;
                budget.known_cost_sum += res.cost_usd;
            }
        }
    }

    let mut out = Vec::new();
    for (key, group) in groups {
        let mut budgets = BTreeMap::new();
        for (max_tokens, agg) in group.budgets {
            let cost_coverage = if agg.observed_rows > 0 {
                agg.known_cost_rows as f64 / agg.observed_rows as f64
            } else {
                0.0
            };
            let known_cost_usd = if agg.known_cost_rows > 0 {
                Some(agg.known_cost_sum)
            } else {
                None
            };
            let evaluation_coverage = if agg.scheduled_attempts > 0 {
                agg.evaluated_attempts as f64 / agg.scheduled_attempts as f64
            } else {
                0.0
            };
            let pass_rate = if agg.evaluated_attempts > 0 {
                Some(agg.correct_responses as f64 / agg.evaluated_attempts as f64)
            } else {
                None
            };
            let coverage_rate = if agg.scheduled_attempts > 0 {
                agg.correct_responses as f64 / agg.scheduled_attempts as f64
            } else if agg.evaluated_attempts > 0 {
                agg.correct_responses as f64 / agg.evaluated_attempts as f64
            } else {
                0.0
            };
            let mut evidence_refs = Vec::new();
            for rid in &agg.run_ids {
                push_unique(&mut evidence_refs, format!("arena_run:{rid}"));
            }
            for rid in &agg.truncated_result_ids {
                push_unique(&mut evidence_refs, format!("arena_result:{rid}"));
            }
            for rid in &agg.result_ids {
                if evidence_refs.len() >= 24 {
                    break;
                }
                push_unique(&mut evidence_refs, format!("arena_result:{rid}"));
            }
            budgets.insert(
                max_tokens,
                OutputBudgetMetrics {
                    max_output_tokens: max_tokens,
                    scheduled_attempts: agg.scheduled_attempts,
                    evaluated_attempts: agg.evaluated_attempts,
                    correct_responses: agg.correct_responses,
                    truncations: agg.truncations,
                    other_provider_errors: agg.other_provider_errors,
                    median_latency_ms: median_f64(&agg.latencies),
                    known_cost_usd,
                    cost_coverage,
                    evaluation_coverage,
                    pass_rate,
                    coverage_rate,
                    run_ids: agg.run_ids,
                    evidence_refs,
                },
            );
        }
        out.push(OutputBudgetGroup {
            key,
            budgets,
            result_models: group.result_models,
            observation_period: observation_period(
                group.first_ts.as_deref(),
                group.last_ts.as_deref(),
            ),
            latest_observation_at: group.last_ts,
        });
    }
    Ok(out)
}

fn is_non_monotonic(budgets: &[&OutputBudgetMetrics]) -> bool {
    let mut prev: Option<f64> = None;
    for budget in budgets {
        if let Some(prev_rate) = prev {
            if budget.coverage_rate + 1e-9 < prev_rate {
                return true;
            }
        }
        prev = Some(budget.coverage_rate);
    }
    false
}

pub(crate) fn detect_output_budget_candidates(conn: &Connection) -> Result<Vec<Candidate>> {
    let groups = analyze_output_budgets(conn)?;
    let mut candidates = Vec::new();
    for group in groups {
        let budgets: Vec<&OutputBudgetMetrics> = group
            .budgets
            .values()
            .filter(|b| b.scheduled_attempts > 0)
            .collect();
        if budgets.len() < 2 {
            continue;
        }
        let max_coverage = budgets
            .iter()
            .map(|b| b.coverage_rate)
            .fold(0.0_f64, f64::max);
        if max_coverage <= 0.0 {
            continue;
        }
        let Some(selected) = budgets
            .iter()
            .copied()
            .find(|b| (b.coverage_rate - max_coverage).abs() <= 1e-9)
        else {
            continue;
        };
        let baseline = *budgets.first().expect("at least two budgets");
        let has_lower_problem = budgets.iter().any(|b| {
            b.max_output_tokens < selected.max_output_tokens
                && (b.coverage_rate + 1e-9 < selected.coverage_rate || b.truncations > 0)
        });
        if !has_lower_problem {
            continue;
        }

        let non_monotonic = is_non_monotonic(&budgets);
        let small_sample = budgets.iter().any(|b| b.scheduled_attempts < 10);
        let auto_router = group
            .key
            .requested_models
            .to_ascii_lowercase()
            .contains("auto")
            || group
                .result_models
                .iter()
                .any(|m| m.to_ascii_lowercase().contains("auto"));
        let uncertain = non_monotonic || small_sample || auto_router;
        let (confidence, state) = if uncertain {
            (Confidence::Experimental, RecommendationState::Experimental)
        } else if selected.scheduled_attempts >= 20 {
            (Confidence::High, RecommendationState::Actionable)
        } else {
            (Confidence::Medium, RecommendationState::Actionable)
        };

        let max_budget = budgets
            .last()
            .map(|b| b.max_output_tokens)
            .unwrap_or(selected.max_output_tokens);
        let budget_lines: Vec<String> = budgets
            .iter()
            .map(|b| {
                format!(
                    "{}: {}/{} correct ({:.1}%), {} truncated, {} other provider error(s)",
                    b.max_output_tokens,
                    b.correct_responses,
                    b.scheduled_attempts,
                    b.coverage_rate * 100.0,
                    b.truncations,
                    b.other_provider_errors
                )
            })
            .collect();

        let mut impact = format!(
            "Compatible Arena runs for benchmark #{} (models {}, execution_mode={}, context_hash={}, verifier={}, attempts_per_task={}) observed: {}. ",
            group.key.benchmark_id,
            group.key.requested_models,
            group.key.execution_mode,
            if group.key.context_hash.is_empty() {
                "none"
            } else {
                group.key.context_hash.as_str()
            },
            group.key.verifier_version,
            group.key.attempts_per_task,
            budget_lines.join("; ")
        );
        impact.push_str(&format!(
            "At max_output_tokens={} coverage was {:.1}% ({}/{}); the smallest observed budget matching the best observed coverage ({:.1}%) was {} ({}/{}).",
            baseline.max_output_tokens,
            baseline.coverage_rate * 100.0,
            baseline.correct_responses,
            baseline.scheduled_attempts,
            max_coverage * 100.0,
            selected.max_output_tokens,
            selected.correct_responses,
            selected.scheduled_attempts
        ));
        match selected.known_cost_usd {
            Some(cost) => impact.push_str(&format!(
                " Known cost at {} was ${:.6} with {:.0}% cost coverage.",
                selected.max_output_tokens,
                cost,
                selected.cost_coverage * 100.0
            )),
            None => impact
                .push_str(" Cost is unknown for the observed attempts; no cost saving is claimed."),
        }
        if non_monotonic {
            impact.push_str(" Coverage is non-monotonic across budgets.");
        }
        if small_sample {
            impact.push_str(
                " Sample size is small: at least one budget has fewer than 10 scheduled attempts.",
            );
        }
        if auto_router {
            impact.push_str(
                " The model string contains 'auto', so routing/model identity is uncertain.",
            );
        }

        let mut intervention = format!(
            "Try max_output_tokens={} on the same benchmark/model/context/verifier pairing. This is the smallest observed budget matching the best observed correct-response coverage; do not blindly raise to the maximum observed budget ({}).",
            selected.max_output_tokens, max_budget
        );
        if uncertain {
            intervention
                .push_str(" Treat this as an experiment until a larger paired replay confirms it.");
        }

        let latency_text = match (baseline.median_latency_ms, selected.median_latency_ms) {
            (Some(b), Some(s)) => format!(
                "Observed median latency was {:.0} ms at {} and {:.0} ms at {}.",
                b, baseline.max_output_tokens, s, selected.max_output_tokens
            ),
            _ => "Latency evidence is incomplete.".to_string(),
        };
        let cost_text = match selected.known_cost_usd {
            Some(_) => format!(
                "Known cost coverage at {} is {:.0}%.",
                selected.max_output_tokens,
                selected.cost_coverage * 100.0
            ),
            None => "Cost is unknown and is not estimated or treated as zero.".to_string(),
        };
        let expected_tradeoffs = format!(
            "A larger output budget can raise latency and provider cost. {latency_text} {cost_text} Non-monotonic coverage, small samples, and auto-routing weaken causal confidence."
        );
        let verification_method = format!(
            "Re-run the same benchmark, model, context, verifier, and attempts_per_task pairing at max_output_tokens={} with at least 10 scheduled attempts, then compare correct-response coverage, truncations, median latency, and known cost against baseline_metric_json. Palinex records this suggestion only and never executes the experiment automatically.",
            selected.max_output_tokens
        );

        let mut evidence_refs = Vec::new();
        for budget in &budgets {
            for reference in &budget.evidence_refs {
                if evidence_refs.len() >= 32 {
                    break;
                }
                push_unique(&mut evidence_refs, reference.clone());
            }
        }
        let eligible_population: i64 = budgets.iter().map(|b| b.scheduled_attempts).sum();
        let scope_key = group.key.scope_key();
        let recommendation_id = candidate_id(RecommendationCategory::OutputBudget, &scope_key);
        let baseline_metric = json!({
            "group": group.key.clone(),
            "selected_budget": selected.max_output_tokens,
            "baseline_budget": baseline.max_output_tokens,
            "target_coverage_rate": max_coverage,
            "baseline_coverage_rate": baseline.coverage_rate,
            "selected_coverage_rate": selected.coverage_rate,
            "non_monotonic_coverage": non_monotonic,
            "small_sample": small_sample,
            "auto_router_uncertainty": auto_router,
            "budgets": budgets.clone(),
            "latest_observation_at": group.latest_observation_at.clone(),
        });

        candidates.push(Candidate {
            recommendation_id,
            category: RecommendationCategory::OutputBudget,
            project_id: None,
            harness_scope: Some(format!("arena:{}", group.key.execution_mode)),
            model_provider_scope: Some(group.key.requested_models.clone()),
            problem_description: format!(
                "Output token budget limits correct-response coverage on benchmark #{} (models {}, execution_mode={}, context_hash={}).",
                group.key.benchmark_id,
                group.key.requested_models,
                group.key.execution_mode,
                if group.key.context_hash.is_empty() {
                    "none"
                } else {
                    group.key.context_hash.as_str()
                }
            ),
            evidence_refs,
            eligible_population,
            observation_period: group.observation_period.clone(),
            observed_impact: impact,
            proposed_intervention: intervention,
            config_suggestion: None,
            expected_tradeoffs,
            verification_method,
            confidence,
            state,
            baseline_metric: Some(baseline_metric),
            latest_observation_at: group.latest_observation_at.clone(),
        });
    }
    Ok(candidates)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remediation::{list_recommendations, refresh_recommendations};
    use rusqlite::params;
    use serde_json::Value;

    fn test_db() -> Connection {
        let conn = Connection::open_in_memory().expect("open memory db");
        for sql in [
            include_str!("../../migrations/001_initial.sql"),
            include_str!("../../migrations/002_analytics.sql"),
            include_str!("../../migrations/003_analytics_indexes.sql"),
            include_str!("../../migrations/004_telemetry_integrity.sql"),
            include_str!("../../migrations/005_semantic_intelligence.sql"),
            include_str!("../../migrations/006_optimizer_artifacts.sql"),
            include_str!("../../migrations/007_benchmarks_arena.sql"),
            include_str!("../../migrations/008_environments_lab.sql"),
            include_str!("../../migrations/009_context_ab.sql"),
            include_str!("../../migrations/010_executable_benchmarks.sql"),
            include_str!("../../migrations/011_perf_indexes.sql"),
        ] {
            conn.execute_batch(sql).expect("apply schema");
        }
        crate::benchmarks::runner::ensure_arena_identity_columns(&conn).unwrap();
        conn
    }

    fn insert_benchmark(conn: &Connection, id: i64, name: &str) {
        conn.execute(
            "INSERT INTO benchmarks (id, name, version, origin, created_at, updated_at)
             VALUES (?1, ?2, '1', 'synthetic', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            params![id, name],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO benchmark_tasks (
                id, benchmark_id, title, origin, prompt, verification_type, created_at
             ) VALUES (?1, ?2, 'task', 'synthetic', 'prompt', 'exact_match', '2026-01-01T00:00:00Z')",
            params![id, id],
        )
        .unwrap();
    }

    #[derive(Clone)]
    struct Identity {
        benchmark_id: i64,
        revision: &'static str,
        task_set: &'static str,
        models: &'static str,
        execution_mode: &'static str,
        context_hash: &'static str,
        verifier_version: &'static str,
        attempts_per_task: i64,
    }

    impl Default for Identity {
        fn default() -> Self {
            Self {
                benchmark_id: 1,
                revision: "rev-a",
                task_set: "tasks-a",
                models: "[\"openrouter/auto\"]",
                execution_mode: "structured",
                context_hash: "baseline",
                verifier_version: "v1",
                attempts_per_task: 1,
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_run_with_results(
        conn: &Connection,
        run_id: i64,
        identity: &Identity,
        max_output_tokens: i64,
        created_at: &str,
        statuses: &[(&str, &str, f64, i64)],
    ) {
        let total = statuses.len() as i64;
        conn.execute(
            "INSERT INTO arena_runs (
                id, benchmark_id, status, models_json, attempts_per_task, concurrency,
                max_output_tokens, total_requests, completed_requests, estimated_cost_usd,
                started_at, finished_at, created_at, execution_mode, context_hash,
                benchmark_revision_hash, task_set_hash, verifier_version
             ) VALUES (?1, ?2, 'completed', ?3, ?4, 1, ?5, ?6, ?6, 0.0, ?7, ?7, ?7,
                       ?8, ?9, ?10, ?11, ?12)",
            params![
                run_id,
                identity.benchmark_id,
                identity.models,
                identity.attempts_per_task,
                max_output_tokens,
                total,
                created_at,
                identity.execution_mode,
                identity.context_hash,
                identity.revision,
                identity.task_set,
                identity.verifier_version,
            ],
        )
        .unwrap();
        for (idx, (status, error_message, cost_usd, latency_ms)) in statuses.iter().enumerate() {
            conn.execute(
                "INSERT INTO arena_results (
                    run_id, task_id, model, attempt, status, response_text,
                    verifier_output_json, input_tokens, output_tokens, latency_ms,
                    cost_usd, error_message, created_at
                 ) VALUES (?1, ?2, 'openrouter/auto', ?3, ?4, NULL, '{}', 10, 10, ?5, ?6, ?7, ?8)",
                params![
                    run_id,
                    identity.benchmark_id,
                    idx as i64 + 1,
                    *status,
                    *latency_ms,
                    *cost_usd,
                    if error_message.is_empty() {
                        None
                    } else {
                        Some(*error_message)
                    },
                    created_at
                ],
            )
            .unwrap();
        }
    }

    fn five_results(
        passed: usize,
        truncated: usize,
    ) -> Vec<(&'static str, &'static str, f64, i64)> {
        let mut out = Vec::new();
        for i in 0..5 {
            if i < passed {
                out.push(("passed", "", 0.0, 100 + i as i64));
            } else if i < passed + truncated {
                out.push((
                    "error",
                    "provider response truncated (finish_reason=length)",
                    0.0,
                    50,
                ));
            } else {
                out.push(("failed", "", 0.0, 90));
            }
        }
        out
    }

    fn insert_experiment_c_fixture(conn: &Connection) {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/remediation/experiment_c_non_monotonic.json"
        ))
        .expect("parse fixture");
        let benchmark_id = fixture["benchmark_id"].as_i64().unwrap();
        insert_benchmark(conn, benchmark_id, "experiment-c");
        let identity = Identity {
            benchmark_id,
            revision: "exp-c-rev",
            task_set: "exp-c-tasks",
            models: "[\"openrouter/auto\"]",
            execution_mode: "structured",
            context_hash: "baseline",
            verifier_version: "v1",
            attempts_per_task: 1,
        };
        for run in fixture["runs"].as_array().unwrap() {
            let run_id = run["id"].as_i64().unwrap();
            let budget = run["max_output_tokens"].as_i64().unwrap();
            let created_at = run["created_at"].as_str().unwrap();
            let results: Vec<(&str, &str, f64, i64)> = run["results"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| {
                    (
                        r["status"].as_str().unwrap(),
                        r.get("error_message")
                            .and_then(|v| v.as_str())
                            .unwrap_or(""),
                        r["cost_usd"].as_f64().unwrap_or(0.0),
                        r["latency_ms"].as_i64().unwrap_or(0),
                    )
                })
                .collect();
            insert_run_with_results(conn, run_id, &identity, budget, created_at, &results);
        }
    }

    #[test]
    fn unrelated_benchmark_suites_cannot_establish_output_budget_recommendation() {
        let conn = test_db();
        insert_benchmark(&conn, 1, "suite-a");
        insert_benchmark(&conn, 2, "suite-b");
        let mut a = Identity::default();
        a.benchmark_id = 1;
        let mut b = Identity::default();
        b.benchmark_id = 2;
        insert_run_with_results(
            &conn,
            1,
            &a,
            512,
            "2026-01-01T10:00:00Z",
            &five_results(2, 3),
        );
        insert_run_with_results(
            &conn,
            2,
            &b,
            1024,
            "2026-01-02T10:00:00Z",
            &five_results(5, 0),
        );

        let groups = analyze_output_budgets(&conn).unwrap();
        assert_eq!(groups.len(), 2);
        assert!(groups.iter().all(|g| g.budgets.len() == 1));
        assert!(detect_output_budget_candidates(&conn).unwrap().is_empty());

        let report = refresh_recommendations(&conn, None).unwrap();
        assert!(!report
            .recommendations
            .iter()
            .any(|r| r.category == RecommendationCategory::OutputBudget));
    }

    #[test]
    fn different_model_harness_context_combinations_are_never_paired() {
        let conn = test_db();
        insert_benchmark(&conn, 1, "suite");
        let mut run_id = 1_i64;
        let variants: Vec<Identity> = vec![
            Identity {
                models: "[\"model-a\"]",
                ..Identity::default()
            },
            Identity {
                execution_mode: "agentic",
                ..Identity::default()
            },
            Identity {
                context_hash: "other-context",
                ..Identity::default()
            },
            Identity {
                attempts_per_task: 2,
                ..Identity::default()
            },
            Identity {
                revision: "rev-b",
                ..Identity::default()
            },
            Identity {
                task_set: "tasks-b",
                ..Identity::default()
            },
            Identity {
                verifier_version: "v2",
                ..Identity::default()
            },
        ];
        // Each variant has a low-budget truncated run and a high-budget clean
        // run, but the identity differs between the two budgets.
        for (idx, variant) in variants.iter().enumerate() {
            let low = Identity {
                revision: if idx == 4 { "rev-a" } else { variant.revision },
                task_set: if idx == 5 {
                    "tasks-a"
                } else {
                    variant.task_set
                },
                models: if idx == 0 {
                    "[\"openrouter/auto\"]"
                } else {
                    variant.models
                },
                execution_mode: if idx == 1 {
                    "structured"
                } else {
                    variant.execution_mode
                },
                context_hash: if idx == 2 {
                    "baseline"
                } else {
                    variant.context_hash
                },
                attempts_per_task: if idx == 3 {
                    1
                } else {
                    variant.attempts_per_task
                },
                verifier_version: if idx == 6 {
                    "v1"
                } else {
                    variant.verifier_version
                },
                ..Identity::default()
            };
            let high = variant.clone();
            insert_run_with_results(
                &conn,
                run_id,
                &low,
                512,
                "2026-01-01T10:00:00Z",
                &five_results(2, 3),
            );
            run_id += 1;
            insert_run_with_results(
                &conn,
                run_id,
                &high,
                1024,
                "2026-01-02T10:00:00Z",
                &five_results(5, 0),
            );
            run_id += 1;
        }
        let groups = analyze_output_budgets(&conn).unwrap();
        assert!(groups.iter().all(|g| g.budgets.len() == 1));
        assert!(detect_output_budget_candidates(&conn).unwrap().is_empty());
    }

    #[test]
    fn non_monotonic_experiment_selects_smallest_full_coverage_budget_as_experimental() {
        let conn = test_db();
        insert_experiment_c_fixture(&conn);
        let groups = analyze_output_budgets(&conn).unwrap();
        assert_eq!(groups.len(), 1);
        let group = &groups[0];
        assert_eq!(group.budgets.len(), 4);
        let b512 = &group.budgets[&512];
        assert_eq!(b512.scheduled_attempts, 5);
        assert_eq!(b512.correct_responses, 2);
        assert_eq!(b512.truncations, 3);
        assert!((b512.coverage_rate - 0.4).abs() < 1e-9);
        assert_eq!(group.budgets[&1024].correct_responses, 5);
        assert_eq!(group.budgets[&2048].correct_responses, 3);
        assert_eq!(group.budgets[&4096].correct_responses, 5);

        let candidates = detect_output_budget_candidates(&conn).unwrap();
        assert_eq!(candidates.len(), 1);
        let candidate = &candidates[0];
        assert_eq!(candidate.state, RecommendationState::Experimental);
        assert_eq!(candidate.confidence, Confidence::Experimental);
        assert!(candidate
            .proposed_intervention
            .contains("max_output_tokens=1024"));
        let baseline = candidate.baseline_metric.as_ref().unwrap();
        assert_eq!(baseline["selected_budget"].as_i64(), Some(1024));
        assert_eq!(baseline["non_monotonic_coverage"].as_bool(), Some(true));
        assert_eq!(baseline["small_sample"].as_bool(), Some(true));
        assert_eq!(baseline["auto_router_uncertainty"].as_bool(), Some(true));
        assert!(candidate.observed_impact.contains("non-monotonic"));
        assert!(candidate.observed_impact.contains("auto"));

        let report = refresh_recommendations(&conn, None).unwrap();
        let rec = report
            .recommendations
            .iter()
            .find(|r| r.category == RecommendationCategory::OutputBudget)
            .expect("output budget recommendation");
        assert_eq!(rec.state, RecommendationState::Experimental);
        assert_eq!(
            rec.baseline_metric.as_ref().unwrap()["selected_budget"].as_i64(),
            Some(1024)
        );
    }

    #[test]
    fn missing_cost_stays_none_and_never_becomes_zero() {
        let conn = test_db();
        insert_experiment_c_fixture(&conn);
        let groups = analyze_output_budgets(&conn).unwrap();
        for metrics in groups[0].budgets.values() {
            assert!(metrics.known_cost_usd.is_none());
            assert_eq!(metrics.cost_coverage, 0.0);
        }
        let candidates = detect_output_budget_candidates(&conn).unwrap();
        let baseline = candidates[0].baseline_metric.as_ref().unwrap();
        for budget in baseline["budgets"].as_array().unwrap() {
            assert!(budget["known_cost_usd"].is_null());
            assert!(!budget["known_cost_usd"].is_number());
        }
        let report = refresh_recommendations(&conn, None).unwrap();
        let rec = report
            .recommendations
            .iter()
            .find(|r| r.category == RecommendationCategory::OutputBudget)
            .unwrap();
        assert!(rec.observed_impact.contains("Cost is unknown"));
        let stored = list_recommendations(&conn, None, true, 10).unwrap();
        let stored_rec = stored
            .iter()
            .find(|r| r.recommendation_id == rec.recommendation_id)
            .unwrap();
        for budget in stored_rec.baseline_metric.as_ref().unwrap()["budgets"]
            .as_array()
            .unwrap()
        {
            assert!(budget["known_cost_usd"].is_null());
        }
    }

    #[test]
    fn older_arena_schema_without_identity_columns_still_works() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE arena_runs (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                benchmark_id INTEGER,
                models_json TEXT NOT NULL DEFAULT '[]',
                attempts_per_task INTEGER NOT NULL DEFAULT 1,
                max_output_tokens INTEGER NOT NULL DEFAULT 512,
                total_requests INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
             );
             CREATE TABLE arena_results (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                run_id INTEGER NOT NULL,
                task_id INTEGER NOT NULL,
                model TEXT NOT NULL,
                attempt INTEGER NOT NULL DEFAULT 1,
                status TEXT NOT NULL,
                latency_ms INTEGER NOT NULL DEFAULT 0,
                cost_usd REAL NOT NULL DEFAULT 0.0,
                error_message TEXT,
                created_at TEXT NOT NULL
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO arena_runs (id, benchmark_id, models_json, max_output_tokens, total_requests, created_at)
             VALUES (1, 1, '[\"m\"]', 512, 2, '2026-01-01T00:00:00Z'),
                    (2, 1, '[\"m\"]', 1024, 2, '2026-01-02T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO arena_results (run_id, task_id, model, attempt, status, latency_ms, cost_usd, error_message, created_at)
             VALUES (1, 1, 'm', 1, 'passed', 100, 0.0, NULL, '2026-01-01T00:00:00Z'),
                    (1, 1, 'm', 2, 'error', 0, 0.0, 'truncated finish_reason=length', '2026-01-01T00:00:00Z'),
                    (2, 1, 'm', 1, 'passed', 100, 0.0, NULL, '2026-01-02T00:00:00Z'),
                    (2, 1, 'm', 2, 'passed', 100, 0.0, NULL, '2026-01-02T00:00:00Z');",
        )
        .unwrap();
        let groups = analyze_output_budgets(&conn).unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].budgets.len(), 2);
        assert_eq!(groups[0].budgets[&1024].correct_responses, 2);
    }
}
