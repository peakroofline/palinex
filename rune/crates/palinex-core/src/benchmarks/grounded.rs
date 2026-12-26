//! Grounded benchmark compiler (redacted Task Dossier -> SWE-bench-style
//! git_patch_test spec) and adversarial spec audit gate.

use anyhow::{anyhow, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::environments::discovery::get_environment;
use crate::environments::executor::{
    collect_context_for_paths, collect_target_file_context, is_lock_or_generated, is_test_path,
    latest_verification, list_repo_files_at_commit, read_file_at_commit,
};
use crate::inference::{CancellationToken, ChatMessage, CompletionRequest, SemanticBackend};
use crate::redaction::{RedactionPolicy, Redactor};
use crate::tasks::load_classified_session_events;

use super::builder::{
    create_benchmark, get_benchmark_detail, get_benchmark_row, get_full_tasks, insert_task,
};
use super::schema::{BenchmarkDetail, BenchmarkTaskFull, NewBenchmark, NewBenchmarkTask};
use super::verifiers::{validate_task_parts_with_options, ValidationCheck};

pub const GROUNDED_SCHEMA_NAME: &str = "grounded_benchmark_spec";
pub const AUDIT_SCHEMA_NAME: &str = "benchmark_spec_audit";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CompileBenchmarkRequest {
    pub dry_run: bool,
    pub context_mode: Option<String>,
}

fn normalize_context_mode(raw: Option<&str>) -> &'static str {
    match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("guided") => "guided",
        _ => "blind_repo_tree",
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct GroundedSpec {
    title: String,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    difficulty: Option<String>,
    prompt: String,
    #[serde(default)]
    constraints: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AuditRequest {
    pub auditor_model: Option<String>,
    pub task_ids: Option<Vec<i64>>,
    /// Explicit opt-in for the external (Fireworks) adversarial auditor.
    /// `None`/`false` runs the fast deterministic audit only so the endpoint
    /// never blocks on a slow or unreachable provider.
    pub use_model: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditIssue {
    pub severity: String,
    pub kind: String,
    pub detail: String,
    pub suggestion: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkTaskAudit {
    pub id: i64,
    pub task_id: i64,
    pub auditor_model: String,
    pub leakage_risk: String,
    pub underspecified_risk: String,
    pub verdict: String,
    pub issues: Vec<AuditIssue>,
    pub notes: Option<String>,
    pub audited_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditResponse {
    pub benchmark_id: i64,
    pub audited_tasks: usize,
    pub downgraded_tasks: usize,
    pub audits: Vec<BenchmarkTaskAudit>,
}

fn strip_json_fence(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let rest = rest.trim_start_matches(|c: char| c.is_ascii_alphabetic());
        let rest = rest.trim_start_matches(['\r', '\n']);
        if let Some(end) = rest.rfind("```") {
            return rest[..end].trim().to_string();
        }
        return rest.trim().to_string();
    }
    trimmed.to_string()
}

fn spec_string(record: &crate::environments::EnvironmentRecord, key: &str) -> Option<String> {
    record
        .spec
        .as_ref()
        .and_then(|v| v.get(key))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn collect_sensitive_terms(
    conn: &Connection,
    env: &crate::environments::EnvironmentRecord,
) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    let mut push = |value: Option<String>| {
        if let Some(v) = value {
            let trimmed = v.trim().to_string();
            if trimmed.chars().count() >= 3 && !terms.iter().any(|t| t == &trimmed) {
                terms.push(trimmed);
            }
        }
    };
    push(env.project_name.clone());
    push(env.repo_path.clone());
    push(env.source_session_id.clone());
    push(Some(env.name.clone()));
    if let Some(project_id) = env.project_id {
        if let Ok(Some((name, remote, root))) = conn
            .query_row(
                "SELECT name, git_remote, root_path FROM projects WHERE id = ?1",
                params![project_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()
        {
            push(Some(name));
            push(remote);
            push(Some(root));
        }
    }
    push(spec_string(env, "project_name"));
    push(spec_string(env, "project_root"));
    push(spec_string(env, "git_remote"));
    push(spec_string(env, "objective"));
    terms
}

fn build_task_dossier(
    conn: &Connection,
    env: &crate::environments::EnvironmentRecord,
    context_mode: &str,
) -> Result<(Value, Vec<String>, String)> {
    let repo_path = env
        .repo_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("environment has no repo_path"))?;
    let base_commit = env
        .base_commit
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("environment has no base_commit; run mine-git first"))?;
    let verify_cmd = env
        .verify_cmd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("environment has no verify_cmd"))?;
    let code_patch = env
        .code_patch
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| anyhow!("environment has no code_patch; run mine-git first"))?;
    let test_patch = env.test_patch.clone().unwrap_or_default();

    let mut human_prompts: Vec<Value> = Vec::new();
    let mut corrections: Vec<Value> = Vec::new();
    if let Some(session_id) = env.source_session_id.as_deref() {
        if let Ok(events) = load_classified_session_events(conn, session_id, "unknown") {
            for ev in &events {
                if ev.provenance == "human" && !ev.is_duplicate && !ev.content.trim().is_empty() {
                    human_prompts.push(json!({
                        "event_id": ev.event_id,
                        "seq": ev.seq,
                        "text": ev.content.chars().take(800).collect::<String>(),
                    }));
                }
                if matches!(
                    ev.interaction_intent.as_str(),
                    "correction" | "retry_instruction" | "requirement_change" | "rejection"
                ) && !ev.is_duplicate
                    && !ev.content.trim().is_empty()
                {
                    corrections.push(json!({
                        "event_id": ev.event_id,
                        "seq": ev.seq,
                        "intent": ev.interaction_intent,
                        "text": ev.content.chars().take(500).collect::<String>(),
                    }));
                }
            }
        }
    }
    human_prompts.truncate(12);
    corrections.truncate(12);
    let latest = latest_verification(conn, env.id)?;
    let failing_output = latest
        .as_ref()
        .and_then(|v| v.fail_before_output.as_deref())
        .map(|s| {
            let count = s.chars().count();
            if count > 4000 {
                s.chars().skip(count - 4000).collect::<String>()
            } else {
                s.to_string()
            }
        })
        .unwrap_or_default();
    let repo_path_obj = Path::new(repo_path);
    let target_context = collect_target_file_context(repo_path_obj, base_commit, code_patch)?;
    let target_files: Vec<String> = target_context.iter().map(|c| c.path.clone()).collect();
    let objective = spec_string(env, "objective")
        .or_else(|| spec_string(env, "session_title"))
        .unwrap_or_else(|| env.name.clone());
    let repo_files = list_repo_files_at_commit(repo_path_obj, base_commit).unwrap_or_default();
    let starter_code = if context_mode == "blind_repo_tree" {
        let mut filtered: Vec<String> = repo_files
            .iter()
            .filter(|p| !is_lock_or_generated(p))
            .take(200)
            .cloned()
            .collect();
        filtered.sort();
        let manifest_name = [
            "Cargo.toml",
            "pyproject.toml",
            "package.json",
            "go.mod",
            "requirements.txt",
        ]
        .iter()
        .find(|m| repo_files.iter().any(|f| f == *m) && !target_files.iter().any(|t| t == *m))
        .copied();
        let manifest_block = manifest_name
            .and_then(|name| {
                read_file_at_commit(repo_path_obj, base_commit, name)
                    .ok()
                    .flatten()
                    .map(|content| {
                        format!(
                            "Manifest ({name}):\n```\n{}\n```\n\n",
                            content.chars().take(4000).collect::<String>()
                        )
                    })
            })
            .unwrap_or_default();
        format!(
            "Repository file tree at base commit ({} file(s) shown):\n{}\n\n{manifest_block}Use the repository tree and manifest to localize the relevant files yourself.",
            filtered.len(),
            filtered.join("\n")
        )
    } else {
        let mut all_paths: Vec<String> = target_files.clone();
        let mut distractors = 0usize;
        for target in &target_files {
            if distractors >= 3 {
                break;
            }
            let target_dir = Path::new(target)
                .parent()
                .and_then(|p| p.to_str())
                .unwrap_or("");
            for candidate in &repo_files {
                if distractors >= 3 || all_paths.len() >= 6 {
                    break;
                }
                if all_paths.contains(candidate)
                    || is_test_path(candidate)
                    || is_lock_or_generated(candidate)
                {
                    continue;
                }
                let candidate_dir = Path::new(candidate)
                    .parent()
                    .and_then(|p| p.to_str())
                    .unwrap_or("");
                if candidate_dir == target_dir {
                    all_paths.push(candidate.clone());
                    distractors += 1;
                }
            }
        }
        let contexts =
            collect_context_for_paths(repo_path_obj, base_commit, &all_paths, 6, 4_000, 16_000)?;
        contexts
            .iter()
            .map(|c| format!("// {}\n{}", c.path, c.content))
            .collect::<Vec<_>>()
            .join("\n\n")
    };

    let mut dossier = json!({
        "environment_id": env.id,
        "name": env.name,
        "objective": objective,
        "language": env.language,
        "verify_cmd": verify_cmd,
        "base_commit": base_commit,
        "context_mode": context_mode,
        "human_prompts": human_prompts,
        "corrections": corrections,
        "test_patch": test_patch,
        "code_patch": code_patch,
        "failing_test_output_tail": failing_output,
        "target_files": target_files,
        "target_context": target_context,
        "redaction_placeholder": true
    });
    let mut redactor = Redactor::new(RedactionPolicy {
        sensitive_terms: collect_sensitive_terms(conn, env),
        redact_all_urls: true,
        allow_high_risk_submission: false,
    });
    redactor.redact_json(&mut dossier);
    Ok((dossier, target_files, starter_code))
}

fn sanitize_blind_prompt(prompt: &str, target_files: &[String]) -> String {
    let mut out = prompt.to_string();
    for file in target_files {
        let file = file.trim();
        if file.is_empty() {
            continue;
        }
        out = out.replace(file, "the relevant module");
        if let Some(name) = Path::new(file).file_name().and_then(|n| n.to_str()) {
            if name.chars().count() >= 3 {
                out = out.replace(name, "the relevant module");
            }
        }
    }
    out
}

fn grounded_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["title", "category", "difficulty", "prompt", "constraints"],
        "properties": {
            "title": {"type": "string", "minLength": 1},
            "category": {"type": "string"},
            "difficulty": {"type": "string"},
            "prompt": {"type": "string", "minLength": 80},
            "constraints": {"type": "array", "items": {"type": "string"}}
        }
    })
}

fn grounded_system_prompt(schema: &Value) -> String {
    format!(
        "You are the Palinex grounded benchmark author.\n\
You receive a redacted Task Dossier containing an objective, failing test patch, target file context, and a hidden ground-truth code patch marked DO NOT LEAK.\n\
Write a clean, self-contained SWE-bench-style issue description that specifies every requirement tested by test_patch WITHOUT leaking solution code, hunk lines, private paths, secrets, or the code_patch.\n\
Return only JSON matching the schema:\n{}",
        serde_json::to_string(schema).unwrap_or_else(|_| "{}".to_string())
    )
}

fn deterministic_draft(
    env: &crate::environments::EnvironmentRecord,
    dossier: &Value,
    target_files: &[String],
    context_mode: &str,
) -> GroundedSpec {
    let objective = dossier
        .get("objective")
        .and_then(|v| v.as_str())
        .unwrap_or("implement the required behavior");
    let verify_cmd = dossier
        .get("verify_cmd")
        .and_then(|v| v.as_str())
        .unwrap_or("run the test suite");
    let failing_tail = dossier
        .get("failing_test_output_tail")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let mut failure_summary = if failing_tail.trim().is_empty() {
        "The added tests fail at the base commit.".to_string()
    } else {
        failing_tail
            .lines()
            .rev()
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n")
    };
    let files = if context_mode == "blind_repo_tree" {
        "Localize the relevant files from the repository tree and manifest in the task context."
            .to_string()
    } else if target_files.is_empty() {
        "the repository files touched by the tests".to_string()
    } else {
        target_files.join(", ")
    };
    if context_mode == "blind_repo_tree" {
        failure_summary = sanitize_blind_prompt(&failure_summary, target_files);
    }
    let target_line = if context_mode == "blind_repo_tree" {
        String::new()
    } else {
        format!("Target files: {files}\n\n")
    };
    let prompt = format!(
        "In this repository at the base commit, implement the behavior required by the failing tests.\n\nObjective: {objective}\n\n{target_line}{}Observed failure summary:\n```\n{failure_summary}\n```\n\nVerification command: `{verify_cmd}`\n\nReturn a unified diff that makes the tests pass without modifying the tests.",
        if context_mode == "blind_repo_tree" {
            format!("{}\n\n", files)
        } else {
            String::new()
        }
    );
    GroundedSpec {
        title: format!("{} (grounded)", env.name),
        category: Some("bug_fix_debug".to_string()),
        difficulty: Some("medium".to_string()),
        prompt,
        constraints: vec![
            "Return only a valid unified diff (git apply compatible).".to_string(),
            "Do not modify test files.".to_string(),
            "Keep the change minimal and consistent with the target file context.".to_string(),
        ],
    }
}

/// Compile a grounded benchmark from a mined/verified environment using the
/// default blind repository-tree context mode.
#[allow(dead_code)]
pub async fn compile_benchmark_from_environment(
    db: Arc<Mutex<Connection>>,
    backend: Option<&dyn SemanticBackend>,
    model: &str,
    environment_id: i64,
    dry_run: bool,
    cancel: &CancellationToken,
) -> Result<BenchmarkDetail> {
    compile_benchmark_from_environment_with_context(
        db,
        backend,
        model,
        environment_id,
        dry_run,
        None,
        cancel,
    )
    .await
}

/// Compile a grounded benchmark with an explicit context mode
/// (`blind_repo_tree` default, or `guided` with target + distractor files).
pub async fn compile_benchmark_from_environment_with_context(
    db: Arc<Mutex<Connection>>,
    backend: Option<&dyn SemanticBackend>,
    model: &str,
    environment_id: i64,
    dry_run: bool,
    context_mode: Option<&str>,
    cancel: &CancellationToken,
) -> Result<BenchmarkDetail> {
    let context_mode = normalize_context_mode(context_mode);
    let (env, dossier, target_files, starter_code, env_verified, warning) = {
        let conn = db.lock().unwrap();
        let env = get_environment(&conn, environment_id)?
            .ok_or_else(|| anyhow!("environment {environment_id} not found"))?;
        let (dossier, target_files, starter_code) = build_task_dossier(&conn, &env, context_mode)?;
        let env_verified = env.fail_to_pass_verified;
        let warning = if env_verified {
            None
        } else {
            Some(
                "environment has not passed the fail-before/pass-after verification gate"
                    .to_string(),
            )
        };
        (
            env,
            dossier,
            target_files,
            starter_code,
            env_verified,
            warning,
        )
    };

    let mut used_model = false;
    let spec = if let Some(backend) = backend.filter(|_| !dry_run) {
        let schema = grounded_schema();
        let request = CompletionRequest {
            model: model.to_string(),
            messages: vec![
                ChatMessage {
                    role: "system".to_string(),
                    content: grounded_system_prompt(&schema),
                },
                ChatMessage {
                    role: "user".to_string(),
                    content: format!(
                        "Write the benchmark issue description from this redacted Task Dossier. Never leak the DO NOT LEAK code_patch.\n{}",
                        serde_json::to_string(&dossier)?
                    ),
                },
            ],
            schema_name: GROUNDED_SCHEMA_NAME.to_string(),
            schema,
            max_tokens: 2_000,
            temperature: 0.0,
            task_key: format!("grounded:compile:{environment_id}"),
            allowed_event_ids: Vec::new(),
        };
        match backend.complete(request, cancel).await {
            Ok(response) => {
                let raw = strip_json_fence(&response.content);
                match serde_json::from_str::<GroundedSpec>(&raw) {
                    Ok(parsed) if !parsed.prompt.trim().is_empty() => {
                        used_model = true;
                        parsed
                    }
                    _ => deterministic_draft(&env, &dossier, &target_files, context_mode),
                }
            }
            Err(_) => deterministic_draft(&env, &dossier, &target_files, context_mode),
        }
    } else {
        deterministic_draft(&env, &dossier, &target_files, context_mode)
    };
    let mut spec = spec;
    if context_mode == "blind_repo_tree" {
        spec.prompt = sanitize_blind_prompt(&spec.prompt, &target_files);
        spec.constraints.push(
            "Localize the relevant files from the repository tree without expecting a file hint."
                .to_string(),
        );
    }

    let verify_cmd = env.verify_cmd.clone().unwrap_or_default();
    let base_commit = env.base_commit.clone().unwrap_or_default();
    let repo_path = env.repo_path.clone().unwrap_or_default();
    let test_patch = env.test_patch.clone().unwrap_or_default();
    let code_patch = env.code_patch.clone().unwrap_or_default();
    let verification_spec = json!({
        "environment_id": environment_id,
        "repo_path": repo_path,
        "base_commit": base_commit,
        "test_patch": test_patch,
        "verify_cmd": verify_cmd,
        "timeout_secs": 60,
        "target_files": target_files,
        "context_mode": context_mode,
        "fail_to_pass_verified": env_verified,
    });
    let verification_spec_json = serde_json::to_string(&verification_spec)?;
    let constraints_json = serde_json::to_string(&spec.constraints)?;
    let mut report = validate_task_parts_with_options(
        &spec.prompt,
        Some(&starter_code),
        "git_patch_test",
        &verification_spec_json,
        Some(&code_patch),
        false,
    );
    if !env_verified {
        let details = warning.clone().unwrap_or_else(|| {
            "environment has not passed the fail-before/pass-after verification gate".to_string()
        });
        report.checks.push(ValidationCheck {
            name: "environment_execution_verified".to_string(),
            passed: false,
            details,
        });
        report.passed = false;
    }
    let final_status = if !used_model || !env_verified {
        "draft".to_string()
    } else if report.passed {
        "validated".to_string()
    } else {
        "failed_validation".to_string()
    };
    report.validation_status = final_status.clone();
    let report_json = serde_json::to_string(&report)?;

    let conn = db.lock().unwrap();
    let benchmark_id = create_benchmark(
        &conn,
        &NewBenchmark {
            name: format!("{} - grounded executable benchmark", env.name),
            description: Some(format!(
                "Compiled from environment #{environment_id} ({}) using a redacted Task Dossier.",
                env.origin
            )),
            version: Some("1".to_string()),
            origin: Some("reconstructed".to_string()),
            language: env.language.clone(),
        },
    )?;
    let task_id = insert_task(
        &conn,
        benchmark_id,
        &NewBenchmarkTask {
            title: spec.title,
            category: spec.category.clone(),
            difficulty: spec.difficulty.clone(),
            origin: Some("reconstructed".to_string()),
            source_session_id: env.source_session_id.clone(),
            prompt: spec.prompt,
            starter_code: Some(starter_code),
            constraints_json: Some(constraints_json),
            verification_type: "git_patch_test".to_string(),
            verification_spec_json,
            reference_solution: Some(code_patch),
            validation_status: Some(final_status),
            validation_report_json: Some(report_json),
        },
    )?;
    let _ = task_id;
    get_benchmark_detail(&conn, benchmark_id)?
        .ok_or_else(|| anyhow!("compiled benchmark not found after insert"))
}

fn extract_reference_hunks(reference: &str) -> Vec<String> {
    let mut hunks = Vec::new();
    let mut current: Vec<String> = Vec::new();
    let flush = |current: &mut Vec<String>, hunks: &mut Vec<String>| {
        if current.len() >= 2 {
            hunks.push(current.join("\n"));
        }
        current.clear();
    };
    for line in reference.lines() {
        if let Some(rest) = line.strip_prefix('+') {
            if !line.starts_with("+++") {
                current.push(rest.trim_end_matches('\r').to_string());
                continue;
            }
        }
        flush(&mut current, &mut hunks);
    }
    flush(&mut current, &mut hunks);
    hunks
}

fn deterministic_audit(task: &BenchmarkTaskFull) -> (String, String, String, Vec<AuditIssue>) {
    let prompt = task.prompt.as_str();
    let reference = task.reference_solution.as_deref().unwrap_or("");
    let mut issues: Vec<AuditIssue> = Vec::new();
    let mut leakage_high = false;
    let mut underspec_score = 0i32;

    if reference.trim().len() >= 8 && prompt.to_lowercase().contains(&reference.to_lowercase()) {
        leakage_high = true;
        issues.push(AuditIssue {
            severity: "high".to_string(),
            kind: "solution_leakage".to_string(),
            detail: "prompt contains the full reference solution".to_string(),
            suggestion: "Remove solution code and describe only required behavior.".to_string(),
        });
    }
    for hunk in extract_reference_hunks(reference) {
        if hunk.chars().count() >= 12 && prompt.contains(&hunk) {
            leakage_high = true;
            issues.push(AuditIssue {
                severity: "high".to_string(),
                kind: "solution_leakage".to_string(),
                detail: "prompt contains a verbatim multi-line hunk from code_patch".to_string(),
                suggestion: "Rewrite the prompt as an issue description without code hunks."
                    .to_string(),
            });
            break;
        }
    }
    if !leakage_high {
        for line in reference.lines() {
            if let Some(rest) = line.strip_prefix('+') {
                if !line.starts_with("+++") {
                    let trimmed = rest.trim();
                    if trimmed.chars().count() >= 8 && prompt.contains(trimmed) {
                        leakage_high = true;
                        issues.push(AuditIssue {
                            severity: "high".to_string(),
                            kind: "solution_leakage".to_string(),
                            detail: format!(
                                "prompt contains a verbatim added line from code_patch: {trimmed}"
                            ),
                            suggestion:
                                "Remove solution lines and describe only required behavior."
                                    .to_string(),
                        });
                        break;
                    }
                }
            }
        }
    }
    let mut redactor = Redactor::new(RedactionPolicy::default());
    let _ = redactor.redact(prompt);
    let report = redactor.report();
    if report.total_replacements > 0 {
        leakage_high = true;
        issues.push(AuditIssue {
            severity: "high".to_string(),
            kind: "secret_or_path_leakage".to_string(),
            detail: format!(
                "prompt contains {} secret/path/url pattern(s) that local redaction would remove",
                report.total_replacements
            ),
            suggestion:
                "Remove secrets, absolute paths, URLs and private identifiers from the prompt."
                    .to_string(),
        });
    }
    let prompt_len = prompt.trim().chars().count();
    if prompt_len < 80 {
        underspec_score += 2;
        issues.push(AuditIssue {
            severity: "high".to_string(),
            kind: "underspecified_prompt".to_string(),
            detail: format!("prompt is very short ({prompt_len} chars)"),
            suggestion: "Describe required behavior, constraints, and verification expectations."
                .to_string(),
        });
    }
    let spec = serde_json::from_str::<Value>(&task.verification_spec_json).unwrap_or(Value::Null);
    let mut expected_files: BTreeSet<String> = BTreeSet::new();
    if let Some(arr) = spec.get("target_files").and_then(|v| v.as_array()) {
        for f in arr.iter().filter_map(|v| v.as_str()) {
            expected_files.insert(f.to_string());
        }
    }
    if let Some(test_patch) = spec.get("test_patch").and_then(|v| v.as_str()) {
        for line in test_patch.lines() {
            if let Some(rest) = line.strip_prefix("+++ ") {
                let path = rest.trim().trim_matches('"');
                if path != "/dev/null" {
                    expected_files.insert(path.strip_prefix("b/").unwrap_or(path).to_string());
                }
            }
        }
    }
    if !expected_files.is_empty() {
        let mentioned = expected_files.iter().any(|f| {
            prompt.contains(f.as_str())
                || prompt.contains(
                    Path::new(f)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(""),
                )
        });
        if !mentioned {
            underspec_score += 1;
            issues.push(AuditIssue {
                severity: "medium".to_string(),
                kind: "missing_target_context".to_string(),
                detail: "prompt does not mention target files or symbols referenced by test_patch"
                    .to_string(),
                suggestion: "Mention the relevant files or symbols at a behavioral level."
                    .to_string(),
            });
        }
    }
    let leakage_risk = if leakage_high { "high" } else { "low" }.to_string();
    let underspecified_risk = if underspec_score >= 2 {
        "high"
    } else if underspec_score == 1 {
        "medium"
    } else {
        "low"
    }
    .to_string();
    let verdict = if leakage_risk == "high" || underspecified_risk == "high" {
        "fail"
    } else if underspecified_risk == "medium" {
        "needs_review"
    } else {
        "pass"
    }
    .to_string();
    (leakage_risk, underspecified_risk, verdict, issues)
}

fn audit_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["leakage_risk", "underspecified_risk", "verdict", "issues", "notes"],
        "properties": {
            "leakage_risk": {"type": "string", "enum": ["low", "medium", "high"]},
            "underspecified_risk": {"type": "string", "enum": ["low", "medium", "high"]},
            "verdict": {"type": "string", "enum": ["pass", "needs_review", "fail"]},
            "issues": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["severity", "kind", "detail", "suggestion"],
                    "properties": {
                        "severity": {"type": "string"},
                        "kind": {"type": "string"},
                        "detail": {"type": "string"},
                        "suggestion": {"type": "string"}
                    }
                }
            },
            "notes": {"type": "string"}
        }
    })
}

fn risk_rank(value: &str) -> u8 {
    match value {
        "high" => 3,
        "medium" => 2,
        "low" => 1,
        _ => 0,
    }
}

fn verdict_rank(value: &str) -> u8 {
    match value {
        "fail" => 3,
        "needs_review" => 2,
        "pass" => 1,
        _ => 0,
    }
}

/// Per-task budget for the external auditor call. On timeout or provider
/// error the deterministic audit result stands, so the endpoint can never
/// hang indefinitely on a slow or unreachable provider.
const AUDIT_MODEL_TIMEOUT_SECS: u64 = 20;

async fn audit_one_task(
    task: &BenchmarkTaskFull,
    backend: Option<&dyn SemanticBackend>,
    auditor_model: &str,
    cancel: &CancellationToken,
) -> (
    String,
    String,
    String,
    Vec<AuditIssue>,
    Option<String>,
    String,
    bool,
) {
    let (mut leakage_risk, mut underspecified_risk, mut verdict, mut issues) =
        deterministic_audit(task);
    let mut notes: Option<String> = None;
    let mut model_used = auditor_model.to_string();
    let mut model_failed = false;
    if let Some(backend) = backend {
        let schema = audit_schema();
        let request = CompletionRequest {
            model: auditor_model.to_string(),
            messages: vec![
                ChatMessage {
                    role: "system".to_string(),
                    content: format!(
                        "You are an adversarial benchmark spec auditor. Detect solution leakage, secret/path leakage, and underspecification. Return only JSON matching the schema:\n{}",
                        serde_json::to_string(&schema).unwrap_or_else(|_| "{}".to_string())
                    ),
                },
                ChatMessage {
                    role: "user".to_string(),
                    content: serde_json::to_string(&json!({
                        "title": task.title,
                        "prompt": task.prompt,
                        "starter_code": task.starter_code,
                        "verification_type": task.verification_type,
                        "verification_spec": serde_json::from_str::<Value>(&task.verification_spec_json).unwrap_or(Value::Null),
                        "code_patch_do_not_leak": task.reference_solution,
                    }))
                    .unwrap_or_default(),
                },
            ],
            schema_name: AUDIT_SCHEMA_NAME.to_string(),
            schema,
            max_tokens: 1_500,
            temperature: 0.0,
            task_key: format!("benchmark:audit:{}", task.id),
            allowed_event_ids: Vec::new(),
        };
        let timed = tokio::time::timeout(
            std::time::Duration::from_secs(AUDIT_MODEL_TIMEOUT_SECS),
            backend.complete(request, cancel),
        )
        .await;
        let response = match timed {
            // Provider timeout: fall back to the deterministic audit.
            Err(_) => {
                model_failed = true;
                None
            }
            // Provider error: fall back to the deterministic audit.
            Ok(Err(_)) => {
                model_failed = true;
                None
            }
            Ok(Ok(response)) => Some(response),
        };
        if let Some(response) = response {
            let raw = strip_json_fence(&response.content);
            if let Ok(value) = serde_json::from_str::<Value>(&raw) {
                let llm_leak = value
                    .get("leakage_risk")
                    .and_then(|v| v.as_str())
                    .unwrap_or("low");
                let llm_under = value
                    .get("underspecified_risk")
                    .and_then(|v| v.as_str())
                    .unwrap_or("low");
                let llm_verdict = value
                    .get("verdict")
                    .and_then(|v| v.as_str())
                    .unwrap_or("needs_review");
                if risk_rank(llm_leak) >= risk_rank(&leakage_risk) {
                    leakage_risk = llm_leak.to_string();
                }
                if risk_rank(llm_under) >= risk_rank(&underspecified_risk) {
                    underspecified_risk = llm_under.to_string();
                }
                if verdict_rank(llm_verdict) >= verdict_rank(&verdict) {
                    verdict = llm_verdict.to_string();
                }
                if let Some(arr) = value.get("issues").and_then(|v| v.as_array()) {
                    for item in arr {
                        let issue = AuditIssue {
                            severity: item
                                .get("severity")
                                .and_then(|v| v.as_str())
                                .unwrap_or("medium")
                                .to_string(),
                            kind: item
                                .get("kind")
                                .and_then(|v| v.as_str())
                                .unwrap_or("audit_issue")
                                .to_string(),
                            detail: item
                                .get("detail")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                            suggestion: item
                                .get("suggestion")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string(),
                        };
                        if !issue.detail.is_empty() {
                            issues.push(issue);
                        }
                    }
                }
                notes = value
                    .get("notes")
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
                    .filter(|s| !s.trim().is_empty());
                if !response.model.trim().is_empty() {
                    model_used = response.model;
                }
            } else {
                // Unparseable provider payload: fall back to deterministic audit.
                model_failed = true;
            }
        }
    }
    // Deterministic high-risk findings are never overridden by an LLM pass.
    if leakage_risk == "high" {
        verdict = "fail".to_string();
    }
    (
        leakage_risk,
        underspecified_risk,
        verdict,
        issues,
        notes,
        model_used,
        model_failed,
    )
}

/// Run deterministic checks plus optional Fireworks adversarial audit.
pub async fn audit_benchmark(
    db: Arc<Mutex<Connection>>,
    backend: Option<&dyn SemanticBackend>,
    default_model: &str,
    benchmark_id: i64,
    req: &AuditRequest,
    cancel: &CancellationToken,
) -> Result<AuditResponse> {
    let (tasks, filter_ids) = {
        let conn = db.lock().unwrap();
        if get_benchmark_row(&conn, benchmark_id)?.is_none() {
            return Err(anyhow!("benchmark not found: {benchmark_id}"));
        }
        let tasks = get_full_tasks(&conn, benchmark_id)?;
        let filter: Option<BTreeSet<i64>> = req
            .task_ids
            .as_ref()
            .map(|ids| ids.iter().copied().collect());
        (tasks, filter)
    };
    let selected: Vec<BenchmarkTaskFull> = tasks
        .into_iter()
        .filter(|t| {
            filter_ids
                .as_ref()
                .map(|ids| ids.is_empty() || ids.contains(&t.id))
                .unwrap_or(true)
        })
        .collect();
    let auditor_model = req
        .auditor_model
        .clone()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| default_model.to_string());
    let mut audits = Vec::new();
    let mut downgraded = 0usize;
    // After the first provider error/timeout, stop calling the external
    // auditor for the remaining tasks and keep the deterministic audit so the
    // request cannot stall on a slow or unreachable provider.
    let mut model_available = backend.is_some();
    for task in &selected {
        let effective_backend = if model_available { backend } else { None };
        let (leakage_risk, underspecified_risk, verdict, issues, notes, model_used, model_failed) =
            audit_one_task(task, effective_backend, &auditor_model, cancel).await;
        if model_failed {
            model_available = false;
        }
        let now = crate::benchmarks::schema::now_rfc3339();
        let issues_json = serde_json::to_string(&issues)?;
        let conn = db.lock().unwrap();
        conn.execute(
            "INSERT INTO benchmark_task_audits
                (task_id, auditor_model, leakage_risk, underspecified_risk, verdict,
                 issues_json, notes, audited_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
            params![
                task.id,
                model_used,
                leakage_risk,
                underspecified_risk,
                verdict,
                issues_json,
                notes,
                now
            ],
        )?;
        let audit_id = conn.last_insert_rowid();
        if leakage_risk == "high" || verdict == "fail" {
            downgraded += 1;
            let mut report_value: Value =
                serde_json::from_str(&task.validation_report_json).unwrap_or_else(|_| json!({}));
            if !report_value.is_object() {
                report_value = json!({});
            }
            if let Some(obj) = report_value.as_object_mut() {
                obj.insert("passed".to_string(), Value::Bool(false));
                obj.insert(
                    "validation_status".to_string(),
                    Value::String("draft".to_string()),
                );
                obj.insert(
                    "audit_findings".to_string(),
                    json!({
                        "audit_id": audit_id,
                        "leakage_risk": leakage_risk,
                        "underspecified_risk": underspecified_risk,
                        "verdict": verdict,
                        "issues": issues,
                    }),
                );
            }
            conn.execute(
                "UPDATE benchmark_tasks
                 SET validation_status = 'draft', validation_report_json = ?1
                 WHERE id = ?2",
                params![serde_json::to_string(&report_value)?, task.id],
            )?;
        }
        audits.push(BenchmarkTaskAudit {
            id: audit_id,
            task_id: task.id,
            auditor_model: model_used,
            leakage_risk,
            underspecified_risk,
            verdict,
            issues,
            notes,
            audited_at: now,
        });
    }
    Ok(AuditResponse {
        benchmark_id,
        audited_tasks: selected.len(),
        downgraded_tasks: downgraded,
        audits,
    })
}

pub fn list_audits(conn: &Connection, benchmark_id: i64) -> Result<Vec<BenchmarkTaskAudit>> {
    let mut stmt = conn.prepare(
        "SELECT a.id, a.task_id, a.auditor_model, a.leakage_risk, a.underspecified_risk,
                a.verdict, a.issues_json, a.notes, a.audited_at
         FROM benchmark_task_audits a
         JOIN benchmark_tasks t ON t.id = a.task_id
         WHERE t.benchmark_id = ?1
         ORDER BY a.audited_at DESC, a.id DESC",
    )?;
    let rows = stmt.query_map(params![benchmark_id], |r| {
        let issues_raw: String = r.get(6)?;
        let issues = serde_json::from_str::<Vec<AuditIssue>>(&issues_raw).unwrap_or_default();
        Ok(BenchmarkTaskAudit {
            id: r.get(0)?,
            task_id: r.get(1)?,
            auditor_model: r.get(2)?,
            leakage_risk: r.get(3)?,
            underspecified_risk: r.get(4)?,
            verdict: r.get(5)?,
            issues,
            notes: r.get(7)?,
            audited_at: r.get(8)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inference::{BoxFuture, CompletionResponse, SemanticBackend, TokenUsage};
    use rusqlite::Connection;
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    const CODE_PATCH: &str = "diff --git a/calc.py b/calc.py\n--- a/calc.py\n+++ b/calc.py\n@@ -1,2 +1,2 @@\n def add(a, b):\n-    return a - b\n+    return a + b\n";
    const TEST_PATCH: &str = "diff --git a/test_calc.py b/test_calc.py\nnew file mode 100644\n--- /dev/null\n+++ b/test_calc.py\n@@ -0,0 +1,3 @@\n+import unittest\n+from calc import add\n+class TestCalc(unittest.TestCase):\n+    def test_add(self):\n+        self.assertEqual(add(2, 3), 5)\n";
    const VERIFY_CMD: &str = "python -m unittest test_calc";

    fn test_conn() -> Connection {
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

    fn temp_repo() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "palinex_grounded_test_{}_{}",
            std::process::id(),
            nonce
        ));
        fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let status = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .status()
                .unwrap();
            assert!(status.success());
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "fixture@example.test"]);
        git(&["config", "user.name", "Fixture"]);
        fs::write(dir.join("calc.py"), "def add(a, b):\n    return a - b\n").unwrap();
        fs::write(
            dir.join("sibling_a.py"),
            "# distractor sibling alpha\nVALUE = 1\n",
        )
        .unwrap();
        fs::write(
            dir.join("sibling_b.py"),
            "# distractor sibling beta\nVALUE = 2\n",
        )
        .unwrap();
        fs::write(
            dir.join("sibling_c.py"),
            "# distractor sibling gamma\nVALUE = 3\n",
        )
        .unwrap();
        git(&["add", "-A"]);
        let status = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["commit", "-q", "-m", "base"])
            .env("GIT_AUTHOR_DATE", "2026-01-01T10:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-01-01T10:00:00Z")
            .status()
            .unwrap();
        assert!(status.success());
        dir
    }

    fn insert_env(conn: &Connection, repo: &Path) -> i64 {
        let base = String::from_utf8_lossy(
            &Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .trim()
        .to_string();
        conn.execute(
            "INSERT INTO environments (
                name, origin, repo_path, language, verify_cmd, base_commit, end_commit,
                test_patch, code_patch, readiness_json, spec_json, checklist_json,
                status, docker_available, created_at, updated_at
             ) VALUES ('calc-fix', 'reconstructed', ?1, 'Python', ?2, ?3, ?3, ?4, ?5, '{}', ?6, '[]',
                       'candidate', 0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            params![
                repo.to_string_lossy().to_string(),
                VERIFY_CMD,
                base,
                TEST_PATCH,
                CODE_PATCH,
                json!({"started_at": "2026-01-01T10:00:00Z", "ended_at": "2026-01-02T10:00:00Z", "objective": "Fix add() so tests pass"}).to_string()
            ],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    struct SpecMock {
        response: String,
    }

    impl SemanticBackend for SpecMock {
        fn backend_name(&self) -> &'static str {
            "spec-mock"
        }
        fn complete<'a>(
            &'a self,
            _request: CompletionRequest,
            _cancel: &'a CancellationToken,
        ) -> BoxFuture<'a, Result<CompletionResponse>> {
            Box::pin(async move {
                Ok(CompletionResponse {
                    content: self.response.clone(),
                    usage: TokenUsage::default(),
                    finish_reason: Some("stop".to_string()),
                    model: "spec-mock-model".to_string(),
                    latency_ms: 1,
                    cost_usd: None,
                })
            })
        }
    }

    #[tokio::test]
    async fn grounded_compiler_persists_reconstructed_git_patch_task() {
        let repo = temp_repo();
        let db = Arc::new(Mutex::new(test_conn()));
        let env_id = {
            let conn = db.lock().unwrap();
            insert_env(&conn, &repo)
        };
        let mock = SpecMock {
            response: json!({
                "title": "Fix add() regression",
                "category": "bug_fix_debug",
                "difficulty": "easy",
                "prompt": "The add(a, b) function in calc.py currently subtracts b from a. Update calc.py so add returns the sum of its two arguments and the added unit test passes. Do not modify the tests.",
                "constraints": ["Return only a unified diff.", "Do not modify test files."]
            })
            .to_string(),
        };
        let detail = compile_benchmark_from_environment_with_context(
            db.clone(),
            Some(&mock as &dyn SemanticBackend),
            "mock-model",
            env_id,
            false,
            Some("guided"),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(detail.benchmark.origin, "reconstructed");
        assert_eq!(detail.tasks.len(), 1);
        let task = &detail.tasks[0];
        assert_eq!(task.origin, "reconstructed");
        let hidden = detail
            .hidden_tests
            .iter()
            .find(|h| h.task_id == task.id)
            .unwrap();
        assert_eq!(hidden.verification_type, "git_patch_test");
        assert!(task
            .starter_code
            .as_deref()
            .unwrap_or("")
            .contains("calc.py"));
        assert!(task.starter_code.as_deref().unwrap_or("").contains("a - b"));
        let spec: Value = serde_json::from_str(&hidden.verification_spec_json).unwrap();
        assert_eq!(spec["environment_id"].as_i64(), Some(env_id));
        assert_eq!(spec["verify_cmd"].as_str(), Some(VERIFY_CMD));
        assert_eq!(spec["context_mode"].as_str(), Some("guided"));
        assert!(hidden
            .reference_solution
            .as_deref()
            .unwrap_or("")
            .contains("calc.py"));
        // Unverified environments must never promote a grounded task to validated.
        assert_eq!(task.validation_status, "draft");
        let report: Value = serde_json::from_str(&task.validation_report_json).unwrap();
        let env_check = report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "environment_execution_verified")
            .expect("environment_execution_verified check must be present");
        assert_eq!(env_check["passed"], false);

        // Deterministic fallback is marked draft for review.
        let fallback = compile_benchmark_from_environment(
            db.clone(),
            None,
            "unconfigured",
            env_id,
            true,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(fallback.tasks[0].validation_status, "draft");
        let _ = fs::remove_dir_all(&repo);
    }

    #[tokio::test]
    async fn unverified_grounded_environment_stays_draft_with_model_spec() {
        let repo = temp_repo();
        let db = Arc::new(Mutex::new(test_conn()));
        let env_id = {
            let conn = db.lock().unwrap();
            insert_env(&conn, &repo)
        };
        let mock = SpecMock {
            response: json!({
                "title": "Fix add() regression",
                "category": "bug_fix_debug",
                "difficulty": "easy",
                "prompt": "The add(a, b) function in calc.py currently subtracts b from a. Update calc.py so add returns the sum of its two arguments and the added unit test passes. Do not modify the tests.",
                "constraints": ["Return only a unified diff.", "Do not modify test files."]
            })
            .to_string(),
        };
        let detail = compile_benchmark_from_environment_with_context(
            db.clone(),
            Some(&mock as &dyn SemanticBackend),
            "mock-model",
            env_id,
            false,
            Some("guided"),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(detail.tasks.len(), 1);
        assert_eq!(detail.tasks[0].validation_status, "draft");
        let report: Value = serde_json::from_str(&detail.tasks[0].validation_report_json).unwrap();
        assert_eq!(report["validation_status"], "draft");
        assert_eq!(report["passed"], false);
        let env_check = report["checks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == "environment_execution_verified")
            .expect("environment_execution_verified check must be present");
        assert_eq!(env_check["passed"], false);
        let _ = fs::remove_dir_all(&repo);
    }

    fn insert_audit_task(
        conn: &Connection,
        prompt: &str,
        reference: &str,
        validation_status: &str,
    ) -> (i64, i64) {
        let benchmark_id = create_benchmark(
            conn,
            &NewBenchmark {
                name: "audit fixture".to_string(),
                description: None,
                version: Some("1".to_string()),
                origin: Some("reconstructed".to_string()),
                language: Some("Python".to_string()),
            },
        )
        .unwrap();
        let spec = json!({
            "environment_id": 1,
            "repo_path": "/tmp/synthetic",
            "base_commit": "0".repeat(40),
            "verify_cmd": VERIFY_CMD,
            "test_patch": TEST_PATCH,
            "timeout_secs": 30,
            "target_files": ["calc.py"]
        });
        let task_id = insert_task(
            conn,
            benchmark_id,
            &NewBenchmarkTask {
                title: "Audit task".to_string(),
                category: Some("bug_fix_debug".to_string()),
                difficulty: Some("easy".to_string()),
                origin: Some("reconstructed".to_string()),
                source_session_id: None,
                prompt: prompt.to_string(),
                starter_code: Some("def add(a, b):\n    return a - b\n".to_string()),
                constraints_json: Some("[]".to_string()),
                verification_type: "git_patch_test".to_string(),
                verification_spec_json: spec.to_string(),
                reference_solution: Some(reference.to_string()),
                validation_status: Some(validation_status.to_string()),
                validation_report_json: Some("{\"passed\":true}".to_string()),
            },
        )
        .unwrap();
        (benchmark_id, task_id)
    }

    #[tokio::test]
    async fn adversarial_audit_flags_leakage_and_downgrades_status() {
        let db = Arc::new(Mutex::new(test_conn()));
        let (benchmark_id, task_id) = {
            let conn = db.lock().unwrap();
            insert_audit_task(
                &conn,
                "Fix calc.py. The solution is:\n    return a + b\nChange the function so add works correctly.",
                CODE_PATCH,
                "validated",
            )
        };
        let response = audit_benchmark(
            db.clone(),
            None,
            "deterministic",
            benchmark_id,
            &AuditRequest::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(response.audited_tasks, 1);
        assert_eq!(response.downgraded_tasks, 1);
        let audit = &response.audits[0];
        assert_eq!(audit.leakage_risk, "high");
        assert_eq!(audit.verdict, "fail");
        assert!(audit.issues.iter().any(|i| i.kind == "solution_leakage"));
        let conn = db.lock().unwrap();
        let status: String = conn
            .query_row(
                "SELECT validation_status FROM benchmark_tasks WHERE id = ?1",
                params![task_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, "draft");
        let stored: i64 = conn
            .query_row("SELECT COUNT(*) FROM benchmark_task_audits", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(stored, 1);
    }

    #[tokio::test]
    async fn adversarial_audit_flags_secret_and_path_leakage() {
        let db = Arc::new(Mutex::new(test_conn()));
        let (benchmark_id, _) = {
            let conn = db.lock().unwrap();
            insert_audit_task(
                &conn,
                "Fix calc.py in C:\\Users\\Alice\\secret-repo using key sk-1234567890abcdefghij and verify the behavior with the unit test suite.",
                CODE_PATCH,
                "validated",
            )
        };
        let response = audit_benchmark(
            db,
            None,
            "deterministic",
            benchmark_id,
            &AuditRequest::default(),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let audit = &response.audits[0];
        assert_eq!(audit.leakage_risk, "high");
        assert!(audit
            .issues
            .iter()
            .any(|i| i.kind == "secret_or_path_leakage"));
    }

    #[tokio::test]
    async fn clean_prompt_with_mock_auditor_passes_and_persists() {
        let db = Arc::new(Mutex::new(test_conn()));
        let (benchmark_id, task_id) = {
            let conn = db.lock().unwrap();
            insert_audit_task(
                &conn,
                "In calc.py, update the add(a, b) function so it returns the sum of both arguments. The hidden unit test expects add(2, 3) to equal 5. Do not modify tests and return a unified diff.",
                CODE_PATCH,
                "validated",
            )
        };
        let mock = SpecMock {
            response: json!({
                "leakage_risk": "low",
                "underspecified_risk": "low",
                "verdict": "pass",
                "issues": [],
                "notes": "clean spec"
            })
            .to_string(),
        };
        let response = audit_benchmark(
            db.clone(),
            Some(&mock as &dyn SemanticBackend),
            "mock-auditor",
            benchmark_id,
            &AuditRequest {
                auditor_model: Some("mock-auditor".to_string()),
                task_ids: Some(vec![task_id]),
                use_model: None,
            },
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(response.audits.len(), 1);
        let audit = &response.audits[0];
        assert_eq!(audit.verdict, "pass");
        assert_eq!(audit.leakage_risk, "low");
        assert_eq!(audit.auditor_model, "spec-mock-model");
        assert_eq!(response.downgraded_tasks, 0);
        let conn = db.lock().unwrap();
        let status: String = conn
            .query_row(
                "SELECT validation_status FROM benchmark_tasks WHERE id = ?1",
                params![task_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, "validated");
        let history = list_audits(&conn, benchmark_id).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].verdict, "pass");
    }

    #[tokio::test]
    async fn blind_repo_tree_hides_target_content_and_guided_includes_distractors() {
        let repo = temp_repo();
        let db = Arc::new(Mutex::new(test_conn()));
        let env_id = {
            let conn = db.lock().unwrap();
            insert_env(&conn, &repo)
        };
        let blind = compile_benchmark_from_environment_with_context(
            db.clone(),
            None,
            "unconfigured",
            env_id,
            true,
            Some("blind_repo_tree"),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let blind_task = &blind.tasks[0];
        let blind_starter = blind_task.starter_code.as_deref().unwrap_or("");
        assert!(blind_starter.contains("Repository file tree"));
        assert!(
            !blind_starter.contains("return a - b"),
            "blind starter must not contain target file content"
        );
        assert!(
            !blind_task.prompt.contains("calc.py"),
            "blind prompt must not name the target file: {}",
            blind_task.prompt
        );
        let blind_hidden = blind
            .hidden_tests
            .iter()
            .find(|h| h.task_id == blind_task.id)
            .unwrap();
        let blind_spec: Value = serde_json::from_str(&blind_hidden.verification_spec_json).unwrap();
        assert_eq!(blind_spec["context_mode"].as_str(), Some("blind_repo_tree"));

        let guided = compile_benchmark_from_environment_with_context(
            db.clone(),
            None,
            "unconfigured",
            env_id,
            true,
            Some("guided"),
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let guided_task = &guided.tasks[0];
        let guided_starter = guided_task.starter_code.as_deref().unwrap_or("");
        assert!(guided_starter.contains("return a - b"));
        assert!(guided_starter.contains("sibling_a.py"));
        assert!(guided_starter.contains("distractor sibling alpha"));
        let guided_hidden = guided
            .hidden_tests
            .iter()
            .find(|h| h.task_id == guided_task.id)
            .unwrap();
        let guided_spec: Value =
            serde_json::from_str(&guided_hidden.verification_spec_json).unwrap();
        assert_eq!(guided_spec["context_mode"].as_str(), Some("guided"));
        let _ = fs::remove_dir_all(&repo);
    }
}
