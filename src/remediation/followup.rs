use anyhow::Result;
use rusqlite::Connection;
use serde_json::{json, Value};

use crate::remediation::output_budget::{analyze_output_budgets, OutputBudgetGroupKey};
use crate::remediation::repeated_reads::count_reads_after;
use crate::remediation::schema::{
    FollowupAssessment, FollowupStatus, Recommendation, RecommendationCategory, RecommendationState,
};
use crate::remediation::setup_failures::{command_outcomes_after, signature_occurrences_after};
use crate::remediation::{
    count_events_after, load_recommendation, now_rfc3339, parse_ts, update_followup,
};

struct FollowupOutcome {
    status: FollowupStatus,
    summary: String,
    current_metric: Option<Value>,
    evidence_refs: Vec<String>,
}

fn insufficient(summary: impl Into<String>) -> FollowupOutcome {
    FollowupOutcome {
        status: FollowupStatus::InsufficientEvidence,
        summary: summary.into(),
        current_metric: None,
        evidence_refs: Vec::new(),
    }
}

fn is_newer(observation_at: Option<&str>, baseline_at: &str) -> bool {
    match (observation_at.and_then(parse_ts), parse_ts(baseline_at)) {
        (Some(obs), Some(base)) => obs > base,
        _ => false,
    }
}

fn evaluate_output_budget(conn: &Connection, rec: &Recommendation) -> Result<FollowupOutcome> {
    let Some(baseline) = rec.baseline_metric.as_ref() else {
        return Ok(insufficient(
            "No baseline metric is stored for this recommendation.",
        ));
    };
    let Some(group_value) = baseline.get("group").cloned() else {
        return Ok(insufficient(
            "Baseline metric is missing the Arena pairing key.",
        ));
    };
    let Ok(group_key) = serde_json::from_value::<OutputBudgetGroupKey>(group_value) else {
        return Ok(insufficient(
            "Baseline Arena pairing key could not be decoded.",
        ));
    };
    let Some(selected_budget) = baseline.get("selected_budget").and_then(|v| v.as_i64()) else {
        return Ok(insufficient(
            "Baseline metric is missing the selected output budget.",
        ));
    };
    let baseline_cov = baseline
        .get("selected_coverage_rate")
        .and_then(|v| v.as_f64());
    let groups = analyze_output_budgets(conn)?;
    let Some(group) = groups.iter().find(|g| g.key == group_key) else {
        return Ok(insufficient(
            "No compatible Arena runs exist for the recorded pairing.",
        ));
    };
    if !is_newer(group.latest_observation_at.as_deref(), &rec.updated_at) {
        return Ok(insufficient(format!(
            "No newer eligible Arena observations after {} for max_output_tokens={}.",
            rec.updated_at, selected_budget
        )));
    }
    let Some(metrics) = group.budgets.get(&selected_budget) else {
        return Ok(insufficient(format!(
            "No observations remain at max_output_tokens={}.",
            selected_budget
        )));
    };
    let Some(baseline_cov) = baseline_cov else {
        return Ok(insufficient("Baseline coverage rate is missing."));
    };
    let current_cov = metrics.coverage_rate;
    let (status, verb) = if current_cov > baseline_cov + 1e-9 {
        (FollowupStatus::Improved, "improved")
    } else if current_cov < baseline_cov - 1e-9 {
        (FollowupStatus::Regressed, "regressed")
    } else {
        (FollowupStatus::Unchanged, "remained unchanged")
    };
    let summary = format!(
        "At max_output_tokens={}, correct-response coverage {} from {:.1}% to {:.1}% ({} of {} scheduled attempts) in observations up to {}.",
        selected_budget,
        verb,
        baseline_cov * 100.0,
        current_cov * 100.0,
        metrics.correct_responses,
        metrics.scheduled_attempts,
        group
            .latest_observation_at
            .as_deref()
            .unwrap_or("unknown time")
    );
    Ok(FollowupOutcome {
        status,
        summary,
        current_metric: Some(json!({
            "selected_budget": selected_budget,
            "coverage_rate": current_cov,
            "metrics": metrics,
            "latest_observation_at": group.latest_observation_at,
        })),
        evidence_refs: metrics.evidence_refs.clone(),
    })
}

fn evaluate_setup_failure(conn: &Connection, rec: &Recommendation) -> Result<FollowupOutcome> {
    let Some(baseline) = rec.baseline_metric.as_ref() else {
        return Ok(insufficient(
            "No baseline metric is stored for this recommendation.",
        ));
    };
    let Some(signature) = baseline.get("failure_signature").and_then(|v| v.as_str()) else {
        return Ok(insufficient(
            "Baseline metric is missing the failure signature.",
        ));
    };
    let baseline_occurrences = baseline
        .get("occurrence_count")
        .and_then(|v| v.as_i64())
        .unwrap_or(1);
    let newer = signature_occurrences_after(conn, rec.project_id, signature, &rec.updated_at)?;
    if newer.eligible_events == 0 {
        return Ok(insufficient(format!(
            "No newer eligible events after {} for failure signature '{}'.",
            rec.updated_at, signature
        )));
    }
    let status = if newer.occurrences == 0 {
        FollowupStatus::Improved
    } else if newer.occurrences >= baseline_occurrences
        || rec.state == RecommendationState::Resolved
    {
        FollowupStatus::Regressed
    } else {
        FollowupStatus::Unchanged
    };
    let summary = match status {
        FollowupStatus::Improved => format!(
            "Failure signature '{}' did not recur in {} newer eligible event(s) after {}.",
            signature, newer.eligible_events, rec.updated_at
        ),
        FollowupStatus::Regressed => format!(
            "Failure signature '{}' recurred {} time(s) in {} newer eligible event(s) after {}.",
            signature, newer.occurrences, newer.eligible_events, rec.updated_at
        ),
        FollowupStatus::Unchanged => format!(
            "Failure signature '{}' recurred {} time(s) in {} newer eligible event(s), below the baseline of {}.",
            signature, newer.occurrences, newer.eligible_events, baseline_occurrences
        ),
        FollowupStatus::InsufficientEvidence => unreachable!("handled above"),
    };
    let evidence_refs = newer
        .event_ids
        .iter()
        .map(|id| format!("event:{id}"))
        .collect();
    Ok(FollowupOutcome {
        status,
        summary,
        current_metric: Some(json!({
            "occurrences_after": newer.occurrences,
            "eligible_events_after": newer.eligible_events,
            "baseline_occurrence_count": baseline_occurrences,
        })),
        evidence_refs,
    })
}

fn evaluate_repeated_read(conn: &Connection, rec: &Recommendation) -> Result<FollowupOutcome> {
    let Some(baseline) = rec.baseline_metric.as_ref() else {
        return Ok(insufficient(
            "No baseline metric is stored for this recommendation.",
        ));
    };
    let Some(file_key) = baseline.get("file_key").and_then(|v| v.as_str()) else {
        return Ok(insufficient("Baseline metric is missing the file key."));
    };
    let baseline_reads = baseline
        .get("read_count")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let baseline_sessions = baseline
        .get("session_count")
        .and_then(|v| v.as_i64())
        .unwrap_or(1)
        .max(1);
    let baseline_rate = baseline_reads as f64 / baseline_sessions as f64;
    let newer_events = count_events_after(conn, rec.project_id, &rec.updated_at)?;
    if newer_events == 0 {
        return Ok(insufficient(format!(
            "No newer eligible events after {} for `{}`.",
            rec.updated_at, file_key
        )));
    }
    let (newer_reads, newer_read_sessions) =
        count_reads_after(conn, rec.project_id, file_key, &rec.updated_at)?;
    let current_rate = if newer_read_sessions > 0 {
        newer_reads as f64 / newer_read_sessions as f64
    } else {
        0.0
    };
    let status = if newer_reads == 0 || current_rate < baseline_rate - 1e-9 {
        FollowupStatus::Improved
    } else if current_rate > baseline_rate + 1e-9 {
        FollowupStatus::Regressed
    } else {
        FollowupStatus::Unchanged
    };
    let summary = format!(
        "For `{}`, newer observations after {} contain {} read(s) across {} session(s) (baseline {} read(s) across {} session(s)).",
        file_key,
        rec.updated_at,
        newer_reads,
        newer_read_sessions,
        baseline_reads,
        baseline_sessions
    );
    Ok(FollowupOutcome {
        status,
        summary,
        current_metric: Some(json!({
            "reads_after": newer_reads,
            "read_sessions_after": newer_read_sessions,
            "eligible_events_after": newer_events,
            "baseline_reads_per_session": baseline_rate,
            "current_reads_per_session": current_rate,
        })),
        evidence_refs: vec![format!("file:{file_key}")],
    })
}

fn evaluate_verification_friction(
    conn: &Connection,
    rec: &Recommendation,
) -> Result<FollowupOutcome> {
    let Some(baseline) = rec.baseline_metric.as_ref() else {
        return Ok(insufficient(
            "No baseline metric is stored for this recommendation.",
        ));
    };
    let Some(command_key) = baseline.get("command_key").and_then(|v| v.as_str()) else {
        return Ok(insufficient(
            "Baseline metric is missing the verification command key.",
        ));
    };
    let baseline_rate = baseline
        .get("failure_rate")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let outcomes = command_outcomes_after(conn, rec.project_id, command_key, &rec.updated_at)?;
    if outcomes.eligible_events == 0 {
        return Ok(insufficient(format!(
            "No newer eligible events after {} for verification command `{}`.",
            rec.updated_at, command_key
        )));
    }
    let total = outcomes.failures + outcomes.successes;
    if total == 0 {
        return Ok(insufficient(format!(
            "No newer invocation of verification command `{}` after {}.",
            command_key, rec.updated_at
        )));
    }
    let current_rate = outcomes.failures as f64 / total as f64;
    let status = if current_rate < baseline_rate - 1e-9 {
        FollowupStatus::Improved
    } else if current_rate > baseline_rate + 1e-9 {
        FollowupStatus::Regressed
    } else {
        FollowupStatus::Unchanged
    };
    let summary = format!(
        "Verification command `{}` failed {} time(s) and succeeded {} time(s) after {} (failure rate {:.1}% vs baseline {:.1}%).",
        command_key,
        outcomes.failures,
        outcomes.successes,
        rec.updated_at,
        current_rate * 100.0,
        baseline_rate * 100.0
    );
    let evidence_refs = outcomes
        .event_ids
        .iter()
        .map(|id| format!("event:{id}"))
        .collect();
    Ok(FollowupOutcome {
        status,
        summary,
        current_metric: Some(json!({
            "failures_after": outcomes.failures,
            "successes_after": outcomes.successes,
            "eligible_events_after": outcomes.eligible_events,
            "failure_rate": current_rate,
            "baseline_failure_rate": baseline_rate,
        })),
        evidence_refs,
    })
}

pub(crate) fn evaluate_followup(
    conn: &Connection,
    recommendation_id: &str,
) -> Result<Option<FollowupAssessment>> {
    let Some(rec) = load_recommendation(conn, recommendation_id)? else {
        return Ok(None);
    };
    let evaluated_at = now_rfc3339();
    let outcome = match rec.category {
        RecommendationCategory::OutputBudget => evaluate_output_budget(conn, &rec)?,
        RecommendationCategory::RecurringSetupFailure => evaluate_setup_failure(conn, &rec)?,
        RecommendationCategory::RepeatedContextRead => evaluate_repeated_read(conn, &rec)?,
        RecommendationCategory::VerificationFriction => evaluate_verification_friction(conn, &rec)?,
    };
    let new_state = if rec.state == RecommendationState::Dismissed {
        None
    } else {
        match outcome.status {
            FollowupStatus::Improved => Some(RecommendationState::Resolved),
            FollowupStatus::Regressed => Some(RecommendationState::Regressed),
            FollowupStatus::Unchanged | FollowupStatus::InsufficientEvidence => None,
        }
    };
    let updated_at = if outcome.status == FollowupStatus::InsufficientEvidence {
        None
    } else {
        Some(evaluated_at.as_str())
    };
    update_followup(
        conn,
        recommendation_id,
        outcome.status,
        &outcome.summary,
        new_state,
        updated_at,
    )?;
    let updated = load_recommendation(conn, recommendation_id)?.unwrap_or(rec);
    Ok(Some(FollowupAssessment {
        recommendation_id: updated.recommendation_id.clone(),
        category: updated.category,
        status: outcome.status,
        summary: outcome.summary,
        baseline_metric: updated.baseline_metric.clone(),
        current_metric: outcome.current_metric,
        evidence_refs: outcome.evidence_refs,
        evaluated_at,
        recommendation: updated,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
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

    fn insert_benchmark_and_tasks(conn: &Connection) {
        conn.execute(
            "INSERT INTO benchmarks (id, name, version, origin, created_at, updated_at)
             VALUES (1, 'suite', '1', 'synthetic', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO benchmark_tasks (id, benchmark_id, title, origin, prompt, verification_type, created_at)
             VALUES (1, 1, 'task', 'synthetic', 'prompt', 'exact_match', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
    }

    fn insert_run(
        conn: &Connection,
        run_id: i64,
        budget: i64,
        created_at: &str,
        passed_count: usize,
        total: usize,
    ) {
        conn.execute(
            "INSERT INTO arena_runs (
                id, benchmark_id, status, models_json, attempts_per_task, concurrency,
                max_output_tokens, total_requests, completed_requests, estimated_cost_usd,
                started_at, finished_at, created_at, execution_mode, context_hash,
                benchmark_revision_hash, task_set_hash, verifier_version
             ) VALUES (?1, 1, 'completed', '[\"openrouter/auto\"]', 1, 1, ?2, ?3, ?3, 0.0,
                       ?4, ?4, ?4, 'structured', 'baseline', 'exp-c-rev', 'exp-c-tasks', 'v1')",
            params![run_id, budget, total as i64, created_at],
        )
        .unwrap();
        for idx in 0..total {
            let status = if idx < passed_count {
                "passed"
            } else {
                "failed"
            };
            conn.execute(
                "INSERT INTO arena_results (
                    run_id, task_id, model, attempt, status, verifier_output_json,
                    input_tokens, output_tokens, latency_ms, cost_usd, error_message, created_at
                 ) VALUES (?1, 1, 'openrouter/auto', ?2, ?3, '{}', 10, 10, 100, 0.0, NULL, ?4)",
                params![run_id, idx as i64 + 1, status, created_at],
            )
            .unwrap();
        }
    }

    fn insert_experiment_c(conn: &Connection) {
        insert_benchmark_and_tasks(conn);
        let fixture: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/remediation/experiment_c_non_monotonic.json"
        ))
        .unwrap();
        for run in fixture["runs"].as_array().unwrap() {
            let run_id = run["id"].as_i64().unwrap();
            let budget = run["max_output_tokens"].as_i64().unwrap();
            let created_at = run["created_at"].as_str().unwrap();
            let results = run["results"].as_array().unwrap();
            conn.execute(
                "INSERT INTO arena_runs (
                    id, benchmark_id, status, models_json, attempts_per_task, concurrency,
                    max_output_tokens, total_requests, completed_requests, estimated_cost_usd,
                    started_at, finished_at, created_at, execution_mode, context_hash,
                    benchmark_revision_hash, task_set_hash, verifier_version
                 ) VALUES (?1, 1, 'completed', '[\"openrouter/auto\"]', 1, 1, ?2, ?3, ?3, 0.0,
                           ?4, ?4, ?4, 'structured', 'baseline', 'exp-c-rev', 'exp-c-tasks', 'v1')",
                params![run_id, budget, results.len() as i64, created_at],
            )
            .unwrap();
            for (idx, result) in results.iter().enumerate() {
                conn.execute(
                    "INSERT INTO arena_results (
                        run_id, task_id, model, attempt, status, verifier_output_json,
                        input_tokens, output_tokens, latency_ms, cost_usd, error_message, created_at
                     ) VALUES (?1, 1, 'openrouter/auto', ?2, ?3, '{}', 10, 10, ?4, 0.0, ?5, ?6)",
                    params![
                        run_id,
                        idx as i64 + 1,
                        result["status"].as_str().unwrap(),
                        result["latency_ms"].as_i64().unwrap_or(0),
                        result.get("error_message").and_then(|v| v.as_str()),
                        created_at
                    ],
                )
                .unwrap();
            }
        }
    }

    #[test]
    fn output_budget_followup_reports_insufficient_then_regressed() {
        let conn = test_db();
        insert_experiment_c(&conn);
        let report = crate::remediation::refresh_recommendations(&conn, None).unwrap();
        let rec = report
            .recommendations
            .iter()
            .find(|r| r.category == RecommendationCategory::OutputBudget)
            .unwrap()
            .clone();
        // Move updated_at before the synthetic follow-up run.
        conn.execute(
            "UPDATE remediation_recommendations SET updated_at = '2026-01-05T00:00:00Z'
             WHERE recommendation_id = ?1",
            params![rec.recommendation_id],
        )
        .unwrap();

        let first = crate::remediation::evaluate_followup(&conn, &rec.recommendation_id)
            .unwrap()
            .expect("assessment");
        assert_eq!(first.status, FollowupStatus::InsufficientEvidence);
        assert_eq!(
            first.recommendation.state,
            RecommendationState::Experimental
        );

        // Add a newer run at 1024 with failures, lowering coverage at 1024.
        insert_run(&conn, 5, 1024, "2026-02-01T00:00:00Z", 0, 5);
        let second = crate::remediation::evaluate_followup(&conn, &rec.recommendation_id)
            .unwrap()
            .expect("assessment");
        assert_eq!(second.status, FollowupStatus::Regressed);
        assert_eq!(second.recommendation.state, RecommendationState::Regressed);
        assert!(second.current_metric.is_some());
    }

    #[test]
    fn setup_failure_followup_improves_when_newer_events_show_no_recurrence() {
        let conn = test_db();
        conn.execute(
            "INSERT INTO projects (id, name, root_path, created_at, updated_at)
             VALUES (1, 'repo', 'C:\\repo', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        for (sid, ts) in [
            ("s1", "2026-01-01T10:00:00Z"),
            ("s2", "2026-01-02T10:00:00Z"),
        ] {
            conn.execute(
                "INSERT INTO sessions (id, source_name, project_id, primary_model, started_at, ended_at)
                 VALUES (?1, 'claude_code', 1, 'gpt-5', ?2, ?2)",
                params![sid, ts],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO events (session_id, seq, timestamp, role, event_type, content, tool_name, is_error)
                 VALUES (?1, 1, ?2, 'tool', 'tool_result', 'sh: npm: command not found', 'Bash', 1)",
                params![sid, ts],
            )
            .unwrap();
        }
        let report = crate::remediation::refresh_recommendations(&conn, Some(1)).unwrap();
        let rec = report
            .recommendations
            .iter()
            .find(|r| r.category == RecommendationCategory::RecurringSetupFailure)
            .unwrap()
            .clone();
        conn.execute(
            "UPDATE remediation_recommendations SET updated_at = '2026-01-05T00:00:00Z'
             WHERE recommendation_id = ?1",
            params![rec.recommendation_id],
        )
        .unwrap();

        conn.execute(
            "INSERT INTO sessions (id, source_name, project_id, primary_model, started_at, ended_at)
             VALUES ('s3', 'claude_code', 1, 'gpt-5', '2026-02-01T10:00:00Z', '2026-02-01T10:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events (session_id, seq, timestamp, role, event_type, content, tool_name, is_error)
             VALUES ('s3', 1, '2026-02-01T10:00:00Z', 'tool', 'tool_result', 'all good', 'Bash', 0)",
            [],
        )
        .unwrap();
        let assessment = crate::remediation::evaluate_followup(&conn, &rec.recommendation_id)
            .unwrap()
            .expect("assessment");
        assert_eq!(assessment.status, FollowupStatus::Improved);
        assert_eq!(
            assessment.recommendation.state,
            RecommendationState::Resolved
        );
    }
}
