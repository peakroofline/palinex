//! What the routes answer, with only the fields that the page shows. A
//! missing or null field reads as empty, as in the original page.

use std::collections::BTreeMap;

use serde::de::IgnoredAny;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::logic;

fn or_empty<'de, D: Deserializer<'de>, T: Default + Deserialize<'de>>(
    from: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(from)?.unwrap_or_default())
}

macro_rules! answers {
    ($($(#[$about:meta])* $name:ident { $($field:ident: $kind:ty),* $(,)? })*) => {$(
        $(#[$about])*
        #[derive(Clone, Debug, Default, Deserialize)]
        pub struct $name { $(#[serde(default, deserialize_with = "or_empty")] pub $field: $kind,)* }
    )*};
}

/// JSON inside a text field. It is read once, off the UI thread.
#[derive(Clone, Debug, Default)]
pub struct Inner(pub Value);

impl<'de> Deserialize<'de> for Inner {
    fn deserialize<D: Deserializer<'de>>(from: D) -> Result<Self, D::Error> {
        Ok(Self(match Value::deserialize(from)? {
            Value::String(text) => serde_json::from_str(&text).unwrap_or(Value::Null),
            other => other,
        }))
    }
}

answers! {
    Status { background_scan: Scan }
    Scan { scanning: bool }
    Semantic { fireworks_configured: bool, model: String }
    KeyTest { ok: bool, models: i64, error: String }

    Harness { id: String, name: String, models: Vec<HarnessModel> }
    HarnessModel { id: String, sessions: i64 }
    Providers { openrouter_configured: bool, fireworks_configured: bool, curated_models: Vec<Curated> }
    Curated { id: String, label: String, provider: String }

    Bench {
        id: i64, name: String, description: String, version: String, origin: String, language: String,
        updated_at: String, task_count: i64, has_executable_tasks: bool,
    }
    BenchDetail { benchmark: Bench, tasks: Vec<Task>, hidden_tests: Vec<HiddenTest> }
    Task {
        id: i64, title: String, category: String, difficulty: String, origin: String, source_session_id: Option<String>,
        prompt: String, starter_code: String, constraints_json: Inner, validation_status: String, validation_report_json: Inner,
    }
    HiddenTest { task_id: i64, verification_type: String, verification_spec_json: Inner, reference_solution: Option<String> }
    Audit { task_id: i64, verdict: String, leakage_risk: String, issues: Vec<AuditIssue> }
    AuditIssue { severity: String, kind: String, detail: String, suggestion: String }
    Validated { validated: i64, failed_validation: i64 }
    Audited { audited_tasks: i64, downgraded_tasks: i64 }
    Imported { benchmark: BenchDetail, imported_tasks: i64 }

    RunRow {
        id: i64, benchmark_id: i64, status: String, models: Vec<String>, attempts_per_task: i64, concurrency: i64,
        total_requests: i64, completed_requests: i64, estimated_cost_usd: f64, created_at: String,
    }
    RawRun { example: bool, run: RunRow, progress_percent: f64, tasks: Vec<RunTask>, matrix: Vec<Cell>, results: Vec<Answer> }
    RunTask { id: i64, title: String, category: String, difficulty: String }
    Cell {
        task_id: i64, model: String, attempts: i64, passed: i64, running: i64, median_latency_ms: Option<f64>, cost_usd: f64,
    }
    Answer {
        id: i64, task_id: i64, model: String, attempt: i64, status: String, response_text: String, verifier_output_json: Inner,
        input_tokens: i64, output_tokens: i64, latency_ms: f64, cost_usd: f64, error_message: String, served_model: String,
    }
    Started { run_id: i64 }
    AbStarted { id: i64 }

    Artifact { id: i64, title: String, token_estimate: i64 }
    AbRow { id: i64, artifact_title: String, status: String }
    AbDetail {
        status: String, baseline_pass_rate: f64, optimized_pass_rate: f64, pass_rate_delta: f64,
        integrity: Integrity, comparison_conclusive: Option<bool>, cost_comparison_valid: Option<bool>,
        quality_comparison_valid: Option<bool>, inconclusive_reason: String, evaluation_caveats: Vec<String>, models: Vec<AbModel>,
    }
    Integrity {
        executed: bool, comparable: bool, informative: bool, replicated: bool,
        quality_comparison_valid: Option<bool>, cost_comparison_valid: Option<bool>,
    }
    AbModel {
        model: String, baseline_pass_rate: f64, optimized_pass_rate: f64, pass_rate_delta: f64, latency_delta_ms: Option<f64>,
        cost_delta_usd: f64, baseline_provider_reliability: f64, optimized_provider_reliability: f64,
        baseline_truncation_count: i64, optimized_truncation_count: i64, context_overhead_input_tokens: i64,
    }

    Leaderboard {
        workload_weights: Vec<Weight>, models: Vec<Ranked>, recommendations: BTreeMap<String, Option<Pick>>, notes: Vec<String>,
        workload_total_tasks: i64, matched_caveat: String, escalation_simulation: Option<Escalation>, suspect_tasks: Vec<Suspect>,
        selected_recommendation: Option<Pick>,
    }
    Weight { category: String, weight: f64 }
    Ranked {
        model: String, open_weight: bool, attempts: i64, errors: i64, tasks_evaluated: i64, pass_rate: f64,
        median_latency_ms: Option<f64>, cost_per_pass: Option<f64>, weighted_pass_rate: Option<f64>,
        weighted_coverage: Option<f64>, missing_categories: Vec<String>, provider_error_rate: f64,
    }
    Pick { model: String, reason: String, pass_rate: f64, cost_per_pass: Option<f64>, median_latency_ms: Option<f64> }
    Escalation {
        always_frontier_model: String, always_frontier_pass_rate: f64, always_frontier_cost_usd: f64, daily_driver_model: String,
        escalation_model: String, simulated_pass_rate: f64, simulated_cost_usd: f64, estimated_cost_reduction_pct: f64, matched_tasks: Vec<i64>,
    }
    Suspect { task_id: i64, task_title: String, models_attempted: i64, warning: String }

    Advisor {
        catalog_version: String, eval_mode: String, tasks: i64, corpus: Corpus, cost_estimate: CostEstimate, triage_recommendations: Vec<Advised>,
        authoring_recommendations: Vec<Advised>, cross_family_audit_pair: Vec<Advised>, daily_driver: AdvisedDaily,
    }
    Corpus { sessions: i64, events: i64, verified_environments: i64, candidate_environments: i64 }
    CostEstimate {
        funnel_savings_ratio_vs_naive: f64, grounded_authoring_audit: Stage, per_model_eval: Stage, naive_bruteforce_tokens: i64,
        total_recommended_tokens: i64, total_recommended_cost_usd: f64,
    }
    Stage { input_tokens: i64, output_tokens: i64, estimated_cost_usd: f64, model: String }
    AdvisedDaily { best_quality: Option<Advised>, best_value: Option<Advised>, lowest_cost: Option<Advised> }
    Advised {
        model_id: String, display_name: String, provider_family: String, aa_intelligence_index: f64, aa_coding_index: f64,
        blended_cost_usd_per_m: f64, estimated_corpus_cost_usd: f64, fireworks_available: bool,
    }
    Synced { models_count: i64 }

    SessionRow { id: String, title: String, project_name: String }

    EnvList { summary: EnvSummary, environments: Vec<Env> }
    EnvSummary {
        discovered_candidates: i64, workspace_available: i64, acceptance_evidence: i64, reconstruction_ready: i64,
        independently_verified: i64,
    }
    Env {
        id: i64, project_id: Option<i64>, project_name: String, name: String, language: String, verify_cmd: String, status: String,
        spec_json: Inner, origin_label: String, origin_description: String, source_session_id: String,
        repo_path: String, base_commit: String, checklist: Vec<Check>, candidate_commits: Vec<Commit>,
        dependency_chips: Vec<String>, verify_cmd_warning: String,
    }
    Check { key: String, label: String, status: String, detail: String, evidence: Vec<String> }
    Commit { sha: String, subject: String, label: String, committed_at: String }
    Discovered { candidates: Vec<IgnoredAny>, upserted: i64 }
    Mined { base_commit: String, end_commit: String, target_files: Vec<String>, test_patch: String, code_patch: String }
    Proof {
        verified_fail_to_pass: bool, fail_before_exit: Option<i64>, pass_after_exit: Option<i64>, execution_mode: String,
        duration_ms: i64, forwarded_envs: Vec<String>, preview_url: String, error_message: String, test_patch: String, code_patch: String,
    }
    Preflight {
        ready: bool, execution_mode: String, commit_valid: bool, verify_cmd_configured: bool, executes_untrusted_code_on_host: bool,
        repo_available: bool, docker_available: bool, commit_error: String, docker_error: String, notes: Vec<String>,
    }
    Backends { local_worktree: bool, local_docker: bool, default_backend: String }
}

/// A run with everything that the page derives from its answers.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(from = "RawRun")]
pub struct RunDetail {
    pub example: bool,
    pub run: RunRow,
    pub progress_percent: f64,
    pub tasks: Vec<RunTask>,
    pub results: Vec<Answer>,
    /// `cells[task][model]`, in the order of `tasks` and `run.models`.
    pub cells: Vec<Vec<Option<Cell>>>,
    pub summary: Vec<logic::ModelSummary>,
    pub lanes: Vec<logic::Lane>,
    pub verdict: logic::Verdict,
}

impl RunDetail {
    pub fn is_running(&self) -> bool {
        logic::is_running(&self.run.status)
    }
}

impl From<RawRun> for RunDetail {
    fn from(raw: RawRun) -> Self {
        let RawRun {
            example,
            run,
            progress_percent,
            tasks,
            mut matrix,
            results,
        } = raw;
        let cells = tasks
            .iter()
            .map(|task| {
                run.models
                    .iter()
                    .map(|model| {
                        let at = matrix
                            .iter()
                            .position(|c| c.task_id == task.id && c.model == *model)?;
                        Some(matrix.swap_remove(at))
                    })
                    .collect()
            })
            .collect();
        let summary = logic::model_summary(&run, &results);
        let lanes = logic::race_lanes(&run, &tasks, &results);
        let verdict = logic::verdict(&run, &tasks, &results, &summary);
        Self {
            example,
            run,
            progress_percent,
            tasks,
            results,
            cells,
            summary,
            lanes,
            verdict,
        }
    }
}
