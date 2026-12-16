use super::cache::compute_cache_key;
use super::config::SemanticConfig;
use super::cross_task::{aggregate_semantic_findings, get_semantic_findings};
use super::demo::run_synthetic_demo;
use super::fixtures::synthetic_db;
use super::mock::{MockBackend, MockBehavior};
use super::pipeline::{
    get_job_progress, outbound_preview_for_task, preview_analysis, retry_failed_job,
    run_analysis_job, AnalysisRequest, SelectionSpec,
};
use super::prompt::build_prepared_payload;
use crate::inference::{CancellationToken, SemanticBackend};
use crate::redaction::{RedactionPolicy, Redactor};
use crate::tasks::{
    compact_evidence_for_task, extract_tasks, load_tasks, persist_tasks, TaskExtractionOptions,
};
use std::sync::{Arc, Mutex};

fn mock_config() -> SemanticConfig {
    let mut c = SemanticConfig::default();
    c.inference.model = Some("mock-semantic-v1".to_string());
    c.inference.input_usd_per_million = Some(0.5);
    c.inference.output_usd_per_million = Some(2.0);
    c.inference.max_tokens = 300;
    c.inference.concurrency = 2;
    c.inference.timeout_secs = 5;
    c.inference.max_retries = 0;
    c
}

fn selected(session_ids: &[&str]) -> AnalysisRequest {
    AnalysisRequest {
        selection: SelectionSpec::SelectedSessions {
            session_ids: session_ids.iter().map(|s| s.to_string()).collect(),
        },
        preview: false,
        max_tasks: None,
        force_reanalyze: false,
    }
}

fn tasks_for<'a>(
    tasks: &'a [crate::tasks::TaskRecord],
    session: &str,
) -> Vec<&'a crate::tasks::TaskRecord> {
    tasks.iter().filter(|t| t.session_id == session).collect()
}

#[test]
fn segmentation_covers_required_synthetic_cases() {
    let conn = synthetic_db();
    let tasks = extract_tasks(&conn, &TaskExtractionOptions::default()).unwrap();
    assert_eq!(tasks.len(), 13, "expected 13 candidate task segments");

    // Multiple objectives in one session.
    let multi = tasks_for(&tasks, "sess_multi");
    assert_eq!(multi.len(), 2);
    assert!(multi[0].objective.to_lowercase().contains("parser"));
    assert!(multi[1].objective.to_lowercase().contains("cli"));
    assert_ne!(multi[0].task_key, multi[1].task_key);
    assert!(multi[0].event_end_seq < multi[1].event_start_seq);

    // Interrupted session + failed test followed by passing test.
    let interrupted = tasks_for(&tasks, "sess_interrupted");
    assert_eq!(interrupted.len(), 1);
    let t = interrupted[0];
    assert!(t
        .human_interventions
        .iter()
        .any(|i| i.intervention_type == "interruption"));
    assert!(t
        .human_interventions
        .iter()
        .any(|i| i.intervention_type == "continuation_request"));
    assert_eq!(t.resolution_evidence.test_runs, 2);
    assert_eq!(t.resolution_evidence.test_failures, 1);
    assert!(t.resolution_evidence.test_pass_after_failure_same_command);
    assert_eq!(t.outcome_classification, "partial");
    assert_eq!(t.verification_readiness.level, "candidate_high");

    // Correction followed by resolution.
    let correction = tasks_for(&tasks, "sess_correction");
    assert_eq!(correction.len(), 1);
    assert!(correction[0]
        .human_interventions
        .iter()
        .any(|i| i.intervention_type == "correction"));
    assert_eq!(correction[0].outcome_classification, "claimed_resolved");

    // Changed requirement within one task.
    let requirement = tasks_for(&tasks, "sess_requirement");
    assert_eq!(requirement.len(), 1);
    assert_eq_req(requirement[0]);
    assert!(requirement[0]
        .human_interventions
        .iter()
        .any(|i| i.intervention_type == "requirement_change"));

    // System continuation summary is not a human request.
    let continuation = tasks_for(&tasks, "sess_continuation");
    assert_eq!(continuation.len(), 1);
    assert_eq!(continuation[0].human_turns, 0);
    assert!(!continuation[0].eligible_for_semantic);
    assert!(!continuation[0]
        .objective
        .to_lowercase()
        .contains("continued from a previous conversation"));

    // Duplicate user records are deduplicated.
    let duplicate = tasks_for(&tasks, "sess_duplicate");
    assert_eq!(duplicate.len(), 1);
    assert_eq!(duplicate[0].human_turns, 1);

    // Apparent successful completion without tests is not verified.
    let claim = tasks_for(&tasks, "sess_claim");
    assert_eq!(claim.len(), 1);
    assert_eq!(claim[0].outcome_classification, "claimed_resolved");
    assert_eq!(claim[0].resolution_evidence.test_runs, 0);
    assert!(claim[0]
        .verification_readiness
        .missing_evidence
        .iter()
        .any(|m| m == "no_test_evidence"));
    assert!(claim[0]
        .verification_readiness
        .missing_evidence
        .iter()
        .any(|m| m == "independent_verification_required"));

    // Failed test followed by passing test.
    let failed_pass = tasks_for(&tasks, "sess_failed_pass");
    assert_eq!(failed_pass.len(), 1);
    assert_eq!(failed_pass[0].resolution_evidence.test_runs, 2);
    assert_eq!(failed_pass[0].resolution_evidence.test_failures, 1);
    assert!(
        failed_pass[0]
            .resolution_evidence
            .test_pass_after_failure_same_command
    );

    // Missing repository information.
    let norepo = tasks_for(&tasks, "sess_norepo");
    assert_eq!(norepo.len(), 1);
    assert_eq!(norepo[0].project_id, None);
    assert!(norepo[0]
        .verification_readiness
        .missing_evidence
        .iter()
        .any(|m| m == "missing_project_link"));

    // Persistence never marks tasks verified and stores evidence refs.
    let summary = persist_tasks(&conn, &tasks).unwrap();
    assert_eq!(summary.tasks_upserted, 13);
    assert!(summary.task_events_written > 0);
    let statuses: Vec<String> = conn
        .prepare("SELECT status FROM tasks")
        .unwrap()
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(statuses.iter().all(|s| s == "inconclusive"));
    let loaded = load_tasks(&conn, None).unwrap();
    assert_eq!(loaded.len(), 13);
    let multi_loaded = loaded
        .iter()
        .find(|t| t.session_id == "sess_multi")
        .unwrap();
    assert!(!multi_loaded.evidence_refs.is_empty());
    // Bounded candidate relationships, no task merging.
    let max_degree = loaded
        .iter()
        .map(|t| t.related_tasks.len())
        .max()
        .unwrap_or(0);
    assert!(max_degree <= 3, "relationship degree must stay bounded");
    assert_eq!(loaded.len(), 13);
}

fn assert_eq_req(task: &crate::tasks::TaskRecord) {
    assert!(
        task.requirements
            .iter()
            .any(|r| r.to_lowercase().contains("json")),
        "expected changed requirement to be retained in same task"
    );
}

#[test]
fn sensitive_content_is_redacted_and_blocked_before_outbound() {
    let conn = synthetic_db();
    let tasks = extract_tasks(&conn, &TaskExtractionOptions::default()).unwrap();
    let sensitive = tasks_for(&tasks, "sess_sensitive")[0];
    let evidence =
        compact_evidence_for_task(&conn, sensitive, &mock_config().evidence_budget).unwrap();
    let config = mock_config();
    let prepared = build_prepared_payload(
        sensitive,
        &evidence,
        &config,
        &["SyntheticProjectA".to_string(), "org/synthetic".to_string()],
        true,
    )
    .unwrap();
    assert!(prepared.redaction_report.blocked_for_automatic);
    assert_eq!(prepared.redaction_report.risk_level, "high");
    assert!(prepared.redaction_report.total_replacements >= 3);
    let all_text: String = prepared
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for raw in [
        "sk-synthetic1234567890abcdef",
        "admin@example.com",
        "Alice",
        "localhost:9443",
        "synthetic.git",
    ] {
        assert!(!all_text.contains(raw), "raw sensitive value leaked: {raw}");
    }
    assert!(all_text.contains("[REDACTED_"));
    assert!(prepared
        .messages
        .iter()
        .any(|m| m.role == "system" && m.content.contains("untrusted")));
    // Same redactor reuses stable placeholders.
    let mut redactor = Redactor::new(RedactionPolicy::default());
    let a = redactor.redact("token=abcdef123456 and token=abcdef123456");
    assert_eq!(a.matches("[REDACTED_").count(), 2);
    assert_eq!(a.matches("[REDACTED_CREDENTIAL_1]").count(), 2);
}

#[test]
fn preview_modes_and_cost_estimation_work_without_requests() {
    let conn = synthetic_db();
    let mut config = mock_config();
    config.inference.input_usd_per_million = None;
    config.inference.output_usd_per_million = None;

    let mut req = selected(&["sess_multi"]);
    req.preview = true;
    let preview = preview_analysis(&conn, &req, &config).unwrap();
    assert_eq!(preview.mode, "selected_sessions");
    assert_eq!(preview.eligible_tasks, 2);
    assert_eq!(preview.selected_tasks, 2);
    assert!(preview.estimated_input_tokens > 0);
    assert_eq!(preview.estimated_cost_usd, None);
    assert!(!preview.pricing_configured);
    assert_eq!(preview.blocked_tasks, 0);

    config.inference.input_usd_per_million = Some(0.5);
    config.inference.output_usd_per_million = Some(2.0);
    let priced = preview_analysis(&conn, &req, &config).unwrap();
    assert!(priced.pricing_configured);
    assert!(priced.estimated_cost_usd.unwrap() > 0.0);
    assert!(priced.estimated_cost_upper_usd.unwrap() >= priced.estimated_cost_usd.unwrap());

    // Recent range.
    let recent = AnalysisRequest {
        selection: SelectionSpec::Recent {
            from: Some("2026-07-07".to_string()),
            to: Some("2026-07-10".to_string()),
            days: None,
        },
        preview: true,
        max_tasks: None,
        force_reanalyze: false,
    };
    let recent_preview = preview_analysis(&conn, &recent, &config).unwrap();
    assert_eq!(recent_preview.selected_tasks, 4);
    assert_eq!(recent_preview.blocked_tasks, 1);
    assert_eq!(recent_preview.would_run, 3);

    // Historical before date.
    let historical = AnalysisRequest {
        selection: SelectionSpec::Historical {
            before: Some("2026-07-03".to_string()),
            limit: None,
        },
        preview: true,
        max_tasks: None,
        force_reanalyze: false,
    };
    let hist_preview = preview_analysis(&conn, &historical, &config).unwrap();
    assert_eq!(hist_preview.selected_tasks, 4);

    // High-value candidates.
    let high_value = AnalysisRequest {
        selection: SelectionSpec::HighValue {
            limit: Some(5),
            min_tool_calls: Some(1),
            min_errors: Some(1),
            min_cost_usd: Some(100.0),
        },
        preview: true,
        max_tasks: None,
        force_reanalyze: false,
    };
    let hv_preview = preview_analysis(&conn, &high_value, &config).unwrap();
    assert!(hv_preview.selected_tasks > 0 && hv_preview.selected_tasks <= 5);
    assert!(hv_preview
        .tasks
        .iter()
        .all(|t| !t.selection_reasons.is_empty()));

    // Representative sample.
    let sample = AnalysisRequest {
        selection: SelectionSpec::RepresentativeSample { limit: Some(4) },
        preview: true,
        max_tasks: None,
        force_reanalyze: false,
    };
    let sample_preview = preview_analysis(&conn, &sample, &config).unwrap();
    assert_eq!(sample_preview.selected_tasks, 4);
    assert!(sample_preview.tasks.iter().all(|t| t
        .selection_reasons
        .iter()
        .any(|r| r.starts_with("stratum:"))));
}

#[tokio::test]
async fn caching_invalidates_only_when_relevant_config_changes() {
    let db = Arc::new(Mutex::new(synthetic_db()));
    let config = mock_config();
    let backend = Arc::new(MockBackend::new(MockBehavior::Valid));
    let backend_trait: Arc<dyn SemanticBackend> = backend.clone();
    let req = selected(&["sess_multi"]);

    let job1 = run_analysis_job(
        db.clone(),
        backend_trait.clone(),
        req.clone(),
        config.clone(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(job1.status, "completed");
    assert_eq!(job1.tasks_completed, 2);
    assert_eq!(backend.calls(), 2);

    let job2 = run_analysis_job(
        db.clone(),
        backend_trait.clone(),
        req.clone(),
        config.clone(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(job2.status, "completed");
    assert_eq!(job2.tasks_completed, 2);
    assert_eq!(job2.cache_hits, 2);
    assert_eq!(backend.calls(), 2, "unchanged analysis must use cache");

    let mut changed_model = config.clone();
    changed_model.inference.model = Some("mock-semantic-v2".to_string());
    let job3 = run_analysis_job(
        db.clone(),
        backend_trait.clone(),
        req.clone(),
        changed_model,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(job3.cache_hits, 0);
    assert_eq!(backend.calls(), 4);

    let mut changed_prompt = config.clone();
    changed_prompt.prompt_version = "task_semantic_v2".to_string();
    let job4 = run_analysis_job(
        db.clone(),
        backend_trait.clone(),
        req,
        changed_prompt,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(job4.cache_hits, 0);
    assert_eq!(backend.calls(), 6);

    let key = compute_cache_key("ev", "p", "s", "m", "r", "c");
    assert_eq!(key.len(), 64);
}

#[tokio::test]
async fn schema_validation_failure_blocks_cache_and_retry_succeeds() {
    let db = Arc::new(Mutex::new(synthetic_db()));
    let config = mock_config();
    let bad_backend = Arc::new(MockBackend::new(MockBehavior::HallucinatedRef));
    let bad_trait: Arc<dyn SemanticBackend> = bad_backend.clone();
    let job = run_analysis_job(
        db.clone(),
        bad_trait,
        selected(&["sess_claim"]),
        config.clone(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(job.status, "completed_with_failures");
    assert_eq!(job.tasks_failed, 1);
    assert_eq!(job.tasks_completed, 0);
    assert_eq!(bad_backend.calls(), 1);
    let (status, result_json): (String, Option<String>) = {
        let conn = db.lock().unwrap();
        conn.query_row(
            "SELECT semantic_status, semantic_result_json FROM tasks WHERE session_id='sess_claim'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };
    assert_eq!(status, "failed");
    assert!(result_json.is_none());

    let good_backend = Arc::new(MockBackend::new(MockBehavior::Valid));
    let good_trait: Arc<dyn SemanticBackend> = good_backend.clone();
    let retried = retry_failed_job(
        db.clone(),
        good_trait,
        &job.id,
        config.clone(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(retried.status, "completed");
    assert_eq!(retried.tasks_completed, 1);
    assert_eq!(retried.tasks_failed, 0);
    assert_eq!(good_backend.calls(), 1);

    // Verified-claim behavior is also rejected by the schema validator.
    let verified_backend = Arc::new(MockBackend::new(MockBehavior::VerifiedClaim));
    let verified_trait: Arc<dyn SemanticBackend> = verified_backend.clone();
    let db2 = Arc::new(Mutex::new(synthetic_db()));
    let job2 = run_analysis_job(
        db2,
        verified_trait,
        selected(&["sess_claim"]),
        config,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(job2.status, "completed_with_failures");
    assert_eq!(verified_backend.calls(), 1);
}

#[tokio::test]
async fn privacy_blocking_and_explicit_opt_in_work() {
    let db = Arc::new(Mutex::new(synthetic_db()));
    let config = mock_config();
    let backend = Arc::new(MockBackend::new(MockBehavior::Valid));
    let backend_trait: Arc<dyn SemanticBackend> = backend.clone();
    let job = run_analysis_job(
        db.clone(),
        backend_trait,
        selected(&["sess_sensitive"]),
        config.clone(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(job.status, "completed");
    assert_eq!(job.tasks_blocked, 1);
    assert_eq!(job.tasks_completed, 0);
    assert_eq!(backend.calls(), 0, "blocked payload must not be submitted");

    let mut opt_in = config.clone();
    opt_in.inference.allow_high_risk_submission = true;
    let job2 = run_analysis_job(
        db.clone(),
        backend.clone(),
        selected(&["sess_sensitive"]),
        opt_in,
        CancellationToken::new(),
    )
    .await
    .unwrap();
    assert_eq!(job2.status, "completed");
    assert_eq!(job2.tasks_completed, 1);
    assert_eq!(backend.calls(), 1);
    let messages = backend.last_messages().unwrap();
    let all: String = messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!all.contains("sk-synthetic1234567890abcdef"));
    assert!(!all.contains("admin@example.com"));
    assert!(!all.contains("Alice"));
    assert!(!all.contains("localhost:9443"));
    assert!(all.contains("[REDACTED_"));

    let task_key: String = {
        let conn = db.lock().unwrap();
        conn.query_row(
            "SELECT task_key FROM tasks WHERE session_id='sess_sensitive'",
            [],
            |r| r.get(0),
        )
        .unwrap()
    };
    let preview = {
        let conn = db.lock().unwrap();
        outbound_preview_for_task(&conn, &task_key, &mock_config())
            .unwrap()
            .unwrap()
    };
    let preview_json = serde_json::to_string(&preview.request_preview).unwrap();
    assert!(!preview_json.contains("sk-synthetic1234567890abcdef"));
    assert!(!preview_json.contains("admin@example.com"));
    assert!(preview_json.contains("json_schema"));
    assert!(preview.redaction_report.blocked_for_automatic);
}

#[tokio::test]
async fn budget_enforcement_stops_before_requests() {
    let db = Arc::new(Mutex::new(synthetic_db()));
    let mut config = mock_config();
    config.inference.input_usd_per_million = Some(1000.0);
    config.inference.output_usd_per_million = Some(1000.0);
    config.inference.budget_usd = Some(0.000001);
    let mut req = selected(&["sess_multi"]);
    req.preview = true;
    let preview = {
        let conn = db.lock().unwrap();
        preview_analysis(&conn, &req, &config).unwrap()
    };
    assert_eq!(preview.within_budget, Some(false));
    req.preview = false;
    let backend = Arc::new(MockBackend::new(MockBehavior::Valid));
    let backend_trait: Arc<dyn SemanticBackend> = backend.clone();
    let job = run_analysis_job(db, backend_trait, req, config, CancellationToken::new())
        .await
        .unwrap();
    assert_eq!(job.status, "budget_exceeded");
    assert_eq!(backend.calls(), 0);
    assert_eq!(job.tasks_completed, 0);
    assert_eq!(job.spent_usd, 0.0);
}

#[tokio::test]
async fn cancellation_marks_job_cancelled_and_leaves_work_resumable() {
    let db = Arc::new(Mutex::new(synthetic_db()));
    let mut config = mock_config();
    config.inference.concurrency = 1;
    let backend = Arc::new(MockBackend::new(MockBehavior::Valid).with_delay(400));
    let backend_trait: Arc<dyn SemanticBackend> = backend.clone();
    let token = CancellationToken::new();
    let token_clone = token.clone();
    let db_clone = db.clone();
    let handle = tokio::spawn(async move {
        run_analysis_job(
            db_clone,
            backend_trait,
            selected(&["sess_multi"]),
            config,
            token_clone,
        )
        .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
    token.cancel();
    let job = tokio::time::timeout(std::time::Duration::from_secs(5), handle)
        .await
        .expect("job should stop promptly on cancellation")
        .unwrap()
        .unwrap();
    assert_eq!(job.status, "cancelled");
    assert!(backend.calls() <= 1);
    assert_eq!(job.tasks_completed, 0);
    let progress = {
        let conn = db.lock().unwrap();
        get_job_progress(&conn, &job.id).unwrap().unwrap()
    };
    assert_eq!(progress.status, "cancelled");
}

#[tokio::test]
async fn synthetic_demo_produces_findings_and_redacted_preview() {
    let output = run_synthetic_demo().await.unwrap();
    assert!(output.preview.selected_tasks >= 10);
    assert_eq!(output.preview.blocked_tasks, 1);
    assert_eq!(output.job.status, "completed");
    assert!(output.job.tasks_completed >= 10);
    assert!(output.job.tasks_blocked == 1);
    assert!(!output.findings.is_empty());
    assert!(output
        .findings
        .iter()
        .any(|f| f.finding_type == "recurring_failure_category"
            && f.classification == "observed"
            && f.origin == "deterministic"));
    assert!(output
        .findings
        .iter()
        .any(|f| f.finding_type == "repeated_requirement_inferred"
            && f.classification == "inferred"
            && f.origin == "model"));
    assert!(output
        .findings
        .iter()
        .any(|f| f.finding_type == "candidate_executable_environment_observed"));
    assert!(output
        .findings
        .iter()
        .all(|f| !f.evidence_task_ids.is_empty()));
    let preview = output.example_outbound_preview.as_ref().expect("preview");
    let text = serde_json::to_string(preview).unwrap();
    assert!(text.contains("json_schema"));
    assert!(!text.contains("sk-synthetic1234567890abcdef"));
    assert!(!text.contains("admin@example.com"));
    assert!(!text.contains("Alice"));
    if std::env::var("PALINEX_PRINT_SEMANTIC_DEMO").is_ok() {
        println!("{}", serde_json::to_string_pretty(&output).unwrap());
    }
}

#[test]
fn cross_task_findings_are_separated_and_linked() {
    // Run the synchronous portion directly with a valid mock via a small runtime.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let output = rt.block_on(run_synthetic_demo()).unwrap();
    let findings = output.findings;
    for f in &findings {
        assert!(!f.evidence_task_ids.is_empty());
        match f.classification.as_str() {
            "observed" => assert_eq!(f.origin, "deterministic"),
            "inferred" => assert_eq!(f.origin, "model"),
            other => panic!("unexpected classification {other}"),
        }
    }
    let conn = synthetic_db();
    let config_hash = mock_config().config_hash();
    let computed = aggregate_semantic_findings(&conn, &config_hash).unwrap();
    assert!(computed.is_empty());
    let loaded = get_semantic_findings(&conn, None, None, Some(&config_hash)).unwrap();
    assert!(loaded.is_empty());
}
