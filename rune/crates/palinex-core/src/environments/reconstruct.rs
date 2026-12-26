use anyhow::{anyhow, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use super::discovery::get_environment;
use super::readiness::{commit_exists, evaluate, ChecklistSubject};
use super::{now_rfc3339, EnvironmentRecord, ENVIRONMENTS_SCHEMA_VERSION};
use crate::redaction::{RedactionPolicy, Redactor};

pub const EXECUTION_MODE_DOCKER: &str = "docker_isolated";
pub const EXECUTION_MODE_BUILT_IN: &str = "built_in_verifiers_only";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct PreflightRequest {
    pub base_commit: Option<String>,
    pub verify_cmd: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightResult {
    pub environment_id: i64,
    pub repo_path: Option<String>,
    pub repo_available: bool,
    pub base_commit: Option<String>,
    pub commit_valid: bool,
    pub commit_error: Option<String>,
    pub verify_cmd: Option<String>,
    pub verify_cmd_configured: bool,
    pub docker_available: bool,
    pub docker_error: Option<String>,
    pub execution_mode: String,
    pub executes_untrusted_code_on_host: bool,
    pub ready: bool,
    pub notes: Vec<String>,
    pub checked_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct UpdateEnvironmentRequest {
    pub base_commit: Option<String>,
    pub verify_cmd: Option<String>,
    pub status: Option<String>,
    pub spec_json: Option<serde_json::Value>,
}

fn valid_status(status: &str) -> bool {
    matches!(
        status.trim().to_lowercase().as_str(),
        "candidate" | "draft" | "ready" | "verified" | "failed"
    )
}

fn spec_string(spec: &serde_json::Value, key: &str) -> Option<String> {
    spec.get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn spec_i64(spec: &serde_json::Value, key: &str) -> i64 {
    spec.get(key).and_then(|v| v.as_i64()).unwrap_or(0)
}

fn spec_string_list(spec: &serde_json::Value, key: &str) -> Vec<String> {
    spec.get(key)
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn subject_from_record(record: &EnvironmentRecord) -> ChecklistSubject {
    let spec = record.spec.clone().unwrap_or_else(|| json!({}));
    let objective = spec_string(&spec, "objective").or_else(|| {
        record
            .spec_json
            .as_deref()
            .filter(|s| !s.trim_start().starts_with('{'))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    });
    let session_title = spec_string(&spec, "session_title");
    let started_at = spec_string(&spec, "started_at");
    let test_commands = spec_string_list(&spec, "test_commands");
    let project_manifests = spec_string_list(&spec, "manifests");
    ChecklistSubject {
        source_session_id: record.source_session_id.clone(),
        repo_path: record.repo_path.clone(),
        language: record.language.clone(),
        verify_cmd: record.verify_cmd.clone(),
        base_commit: record.base_commit.clone(),
        status: record.status.clone(),
        objective,
        session_title,
        started_at,
        test_commands,
        test_runs: spec_i64(&spec, "test_runs"),
        test_failures: spec_i64(&spec, "test_failures"),
        fail_to_pass: spec_i64(&spec, "fail_to_pass"),
        project_manifests,
        verifier_path: record.verifier_path.clone(),
        fail_to_pass_verified: record.fail_to_pass_verified,
    }
}

/// Recompute the checklist/readiness from the persisted environment fields
/// without executing any repository or generated code.
pub fn refresh_checklist(conn: &Connection, id: i64) -> Result<Option<EnvironmentRecord>> {
    let Some(record) = get_environment(conn, id)? else {
        return Ok(None);
    };
    let subject = subject_from_record(&record);
    let evaluation = evaluate(&subject);
    let checklist_json = serde_json::to_string(&evaluation.items)?;
    let readiness_json = serde_json::to_string(&evaluation.summary)?;
    conn.execute(
        "UPDATE environments SET checklist_json = ?1, readiness_json = ?2, updated_at = ?3 WHERE id = ?4",
        params![checklist_json, readiness_json, now_rfc3339(), id],
    )?;
    get_environment(conn, id)
}

pub fn update_environment(
    conn: &Connection,
    id: i64,
    request: &UpdateEnvironmentRequest,
) -> Result<Option<EnvironmentRecord>> {
    let Some(existing) = get_environment(conn, id)? else {
        return Ok(None);
    };
    let base_commit = match &request.base_commit {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        None => existing.base_commit.clone(),
    };
    let verify_cmd = match &request.verify_cmd {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        None => existing.verify_cmd.clone(),
    };
    let status = match &request.status {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.eq_ignore_ascii_case("verified") {
                return Err(anyhow!(
                    "verified status can only be granted by fail-to-pass execution verification"
                ));
            }
            if !valid_status(trimmed) {
                return Err(anyhow!(
                    "invalid status '{}'; expected candidate, draft, ready, verified or failed",
                    trimmed
                ));
            }
            trimmed.to_lowercase()
        }
        None => existing.status.clone(),
    };
    let spec_json = match &request.spec_json {
        Some(serde_json::Value::String(raw)) => Some(raw.clone()),
        Some(value) => Some(serde_json::to_string(value)?),
        None => existing.spec_json.clone(),
    };
    let base_commit_changed = base_commit != existing.base_commit;
    let verify_cmd_changed = verify_cmd != existing.verify_cmd;
    let status_changed = status != existing.status;
    let spec_json_changed = match (&request.spec_json, &existing.spec_json) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(serde_json::Value::String(raw)), Some(old)) => raw != old,
        (Some(value), Some(old)) => serde_json::from_str::<serde_json::Value>(old)
            .map(|old_value| &old_value != value)
            .unwrap_or(true),
    };
    if !base_commit_changed && !verify_cmd_changed && !status_changed && !spec_json_changed {
        // No-op saves must be fully idempotent: keep the stored checklist and
        // readiness untouched instead of recomputing them from scratch.
        return Ok(Some(existing));
    }
    let verification_invalidated = base_commit_changed || verify_cmd_changed;
    // Stale verification must never survive an edit to base_commit or verify_cmd.
    let (status, fail_to_pass_verified, last_verified_at) = if verification_invalidated {
        let downgraded_status = if status.eq_ignore_ascii_case("verified") {
            if base_commit.is_some() && verify_cmd.is_some() {
                "ready".to_string()
            } else {
                "candidate".to_string()
            }
        } else {
            status
        };
        (downgraded_status, 0i64, None::<String>)
    } else {
        (
            status,
            if existing.fail_to_pass_verified {
                1i64
            } else {
                0i64
            },
            existing.last_verified_at.clone(),
        )
    };
    conn.execute(
        "UPDATE environments
         SET base_commit = ?1, verify_cmd = ?2, status = ?3, spec_json = ?4,
             fail_to_pass_verified = ?5, last_verified_at = ?6, updated_at = ?7
         WHERE id = ?8",
        params![
            base_commit,
            verify_cmd,
            status,
            spec_json,
            fail_to_pass_verified,
            last_verified_at,
            now_rfc3339(),
            id
        ],
    )?;
    refresh_checklist(conn, id)
}

fn check_docker_daemon() -> (bool, Option<String>) {
    let mut child = match crate::process::command("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(err) => return (false, Some(format!("docker executable unavailable: {err}"))),
    };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return (true, None);
                }
                return (
                    false,
                    Some("docker info returned a non-zero status".to_string()),
                );
            }
            Ok(None) => {
                if started.elapsed() >= Duration::from_millis(1500) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return (
                        false,
                        Some("docker info timed out after 1500ms".to_string()),
                    );
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                return (false, Some(format!("docker readiness check failed: {err}")));
            }
        }
    }
}

/// Phase 1 of preflight: read the environment and resolve requested overrides
/// while holding the database connection.
pub struct PreflightInputs {
    pub existing: EnvironmentRecord,
    pub base_commit: Option<String>,
    pub verify_cmd: Option<String>,
}

pub fn load_preflight_inputs(
    conn: &Connection,
    id: i64,
    request: &PreflightRequest,
) -> Result<Option<PreflightInputs>> {
    let Some(existing) = get_environment(conn, id)? else {
        return Ok(None);
    };
    let base_commit = match &request.base_commit {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        None => existing.base_commit.clone(),
    };
    let verify_cmd = match &request.verify_cmd {
        Some(raw) => {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        None => existing.verify_cmd.clone(),
    };
    Ok(Some(PreflightInputs {
        existing,
        base_commit,
        verify_cmd,
    }))
}

pub struct PreflightEvaluation {
    pub result: PreflightResult,
    pub verification_invalidated: bool,
}

/// Phase 2 of preflight: probe the repository and Docker daemon without
/// holding any database lock.
pub fn evaluate_preflight(inputs: PreflightInputs) -> PreflightEvaluation {
    let PreflightInputs {
        existing,
        base_commit,
        verify_cmd,
    } = inputs;
    let id = existing.id;
    let repo_path = existing.repo_path.clone();
    let repo_path_buf = repo_path
        .as_deref()
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(Path::new);
    let repo_available = repo_path_buf
        .map(|p| p.exists() && p.join(".git").exists())
        .unwrap_or(false);
    let (commit_valid, commit_error) = match (&base_commit, repo_path_buf, repo_available) {
        (Some(sha), Some(path), true) => {
            if commit_exists(path, sha) {
                (true, None)
            } else {
                (
                    false,
                    Some(format!(
                        "base_commit {} does not exist or is not a commit object in the local repository",
                        &sha[..sha.len().min(12)]
                    )),
                )
            }
        }
        (Some(_), _, false) => (
            false,
            Some(
                "local git repository is not available; base_commit cannot be verified".to_string(),
            ),
        ),
        _ => (false, Some("no base_commit selected".to_string())),
    };
    let (docker_available, docker_error) = check_docker_daemon();
    let execution_mode = if docker_available {
        EXECUTION_MODE_DOCKER
    } else {
        EXECUTION_MODE_BUILT_IN
    };
    let verify_cmd_configured = verify_cmd.is_some();
    let ready = repo_available && commit_valid && verify_cmd_configured;
    // Pre-flight edits to base_commit or verify_cmd invalidate any prior
    // fail-to-pass verification so stale verification can never survive edits.
    let base_commit_changed = base_commit != existing.base_commit;
    let verify_cmd_changed = verify_cmd != existing.verify_cmd;
    let verification_invalidated = base_commit_changed || verify_cmd_changed;

    let mut notes = Vec::new();
    if !repo_available {
        notes.push(
            "No local git repository is available for read-only commit verification.".to_string(),
        );
    }
    if let Some(ref err) = commit_error {
        notes.push(err.clone());
    }
    if docker_available {
        notes.push(
            "Docker daemon is reachable; future execution should use docker_isolated mode. Pre-flight itself does not execute code."
                .to_string(),
        );
    } else {
        notes.push(
            "Docker daemon is unavailable; execution_mode is built_in_verifiers_only. Pre-flight does not execute untrusted code on the host OS."
                .to_string(),
        );
    }
    if !verify_cmd_configured {
        notes.push("No verify_cmd is configured for this environment.".to_string());
    }
    notes.push(
        "Pre-flight is read-only: it does not modify the repository or run generated code."
            .to_string(),
    );

    PreflightEvaluation {
        result: PreflightResult {
            environment_id: id,
            repo_path,
            repo_available,
            base_commit,
            commit_valid,
            commit_error,
            verify_cmd,
            verify_cmd_configured,
            docker_available,
            docker_error,
            execution_mode: execution_mode.to_string(),
            executes_untrusted_code_on_host: false,
            ready,
            notes,
            checked_at: now_rfc3339(),
        },
        verification_invalidated,
    }
}

/// Phase 3 of preflight: persist the evaluated state and refresh the checklist
/// while holding the database connection only for the write.
pub fn persist_preflight(
    conn: &Connection,
    evaluation: PreflightEvaluation,
) -> Result<PreflightResult> {
    let invalidated = evaluation.verification_invalidated;
    let result = evaluation.result;
    conn.execute(
        "UPDATE environments
         SET base_commit = ?1, verify_cmd = ?2, docker_available = ?3,
             fail_to_pass_verified = CASE WHEN ?6 THEN 0 ELSE fail_to_pass_verified END,
             last_verified_at = CASE WHEN ?6 THEN NULL ELSE last_verified_at END,
             status = CASE
                 WHEN ?6 AND status = 'verified' AND ?1 IS NOT NULL AND ?2 IS NOT NULL THEN 'ready'
                 WHEN ?6 AND status = 'verified' THEN 'candidate'
                 ELSE status END,
             updated_at = ?4
         WHERE id = ?5",
        params![
            result.base_commit,
            result.verify_cmd,
            if result.docker_available { 1 } else { 0 },
            now_rfc3339(),
            result.environment_id,
            if invalidated { 1 } else { 0 }
        ],
    )?;
    let _ = refresh_checklist(conn, result.environment_id)?;
    Ok(result)
}

/// Convenience wrapper for tests and internal callers that already hold the
/// connection: load inputs, evaluate outside any lock, then persist.
#[allow(dead_code)]
pub fn run_preflight(
    conn: &Connection,
    id: i64,
    request: &PreflightRequest,
) -> Result<Option<PreflightResult>> {
    let Some(inputs) = load_preflight_inputs(conn, id, request)? else {
        return Ok(None);
    };
    let evaluation = evaluate_preflight(inputs);
    Ok(Some(persist_preflight(conn, evaluation)?))
}

fn pseudonym_ref(value: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(value.as_bytes());
    let digest = hasher.finalize();
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("ref_{hex}")
}

fn collect_sensitive_terms(record: &EnvironmentRecord, spec: &serde_json::Value) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    let mut push = |value: Option<String>| {
        if let Some(v) = value {
            let trimmed = v.trim().to_string();
            if trimmed.len() >= 3 && !terms.iter().any(|t| t == &trimmed) {
                terms.push(trimmed);
            }
        }
    };
    push(record.project_name.clone());
    push(record.repo_path.clone());
    push(record.source_session_id.clone());
    push(Some(record.name.clone()));
    push(spec_string(spec, "project_name"));
    push(spec_string(spec, "project_root"));
    push(spec_string(spec, "git_remote"));
    push(spec_string(spec, "session_title"));
    push(spec_string(spec, "objective"));
    if let Some(files) = spec.get("edited_files").and_then(|v| v.as_array()) {
        for file in files.iter().filter_map(|v| v.as_str()).take(10) {
            push(Some(file.to_string()));
        }
    }
    terms
}

/// Export a clean, redacted Environment Manifest suitable for Benchmark Studio.
/// The manifest never contains raw absolute paths, emails, URLs, secrets,
/// project names or source session identifiers.
pub fn export_manifest(conn: &Connection, id: i64) -> Result<Option<serde_json::Value>> {
    let Some(record) = get_environment(conn, id)? else {
        return Ok(None);
    };
    let spec = record.spec.clone().unwrap_or_else(|| json!({}));
    let objective = spec_string(&spec, "objective").or_else(|| {
        record
            .spec_json
            .as_deref()
            .filter(|s| !s.trim_start().starts_with('{'))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    });
    let checklist_value = serde_json::to_value(&record.checklist)?;
    let readiness_value = record
        .readiness
        .clone()
        .map(serde_json::to_value)
        .transpose()?
        .unwrap_or_else(|| json!({}));
    let source_ref = record.source_session_id.as_deref().map(pseudonym_ref);
    let project_ref = record.project_id.map(|pid| format!("project_{pid}"));
    let execution_mode = if record.docker_available {
        EXECUTION_MODE_DOCKER
    } else {
        EXECUTION_MODE_BUILT_IN
    };
    let verification_status = if record.status.eq_ignore_ascii_case("verified") {
        "verified"
    } else {
        "unverified"
    };
    let objective_redacted_input = objective.clone().unwrap_or_default();
    let benchmark_task_draft = json!({
        "title": record.name,
        "objective": objective_redacted_input,
        "language": record.language,
        "base_commit": record.base_commit,
        "verify_command": record.verify_cmd,
        "origin": record.origin,
        "origin_label": record.origin_label,
        "origin_description": record.origin_description,
        "acceptance_checklist": checklist_value,
        "execution_mode": execution_mode,
        "verification_status": verification_status,
        "independently_verified": record.readiness.as_ref().map(|r| r.independently_verified).unwrap_or(false),
    });
    let mut manifest = json!({
        "manifest_version": ENVIRONMENTS_SCHEMA_VERSION,
        "kind": "palinex_environment_manifest",
        "environment_id": record.id,
        "name": record.name,
        "origin": record.origin,
        "origin_label": record.origin_label,
        "origin_description": record.origin_description,
        "status": record.status,
        "language": record.language,
        "base_commit": record.base_commit,
        "verify_cmd": record.verify_cmd,
        "repo_path": record.repo_path,
        "objective": objective,
        "source_session_ref": source_ref,
        "project_ref": project_ref,
        "checklist": checklist_value,
        "readiness": readiness_value,
        "docker_available": record.docker_available,
        "execution_mode": execution_mode,
        "verification_status": verification_status,
        "provenance": {
            "origin": record.origin,
            "derived_not_exact_replay": record.origin == super::ORIGIN_DERIVED,
            "source_session_ref": source_ref,
            "project_ref": project_ref,
            "generated_by": "palinex_environment_lab",
        },
        "benchmark_task_draft": benchmark_task_draft,
        "redaction": {},
        "generated_at": now_rfc3339(),
    });
    let policy = RedactionPolicy {
        sensitive_terms: collect_sensitive_terms(&record, &spec),
        redact_all_urls: true,
        allow_high_risk_submission: false,
    };
    let mut redactor = Redactor::new(policy);
    redactor.redact_json(&mut manifest);
    let report = redactor.report();
    manifest["redaction"] = serde_json::to_value(report)?;
    Ok(Some(manifest))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environments::discovery::{
        discover_and_upsert, get_environment_detail, list_environments,
    };
    use std::fs;
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../migrations/001_initial.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../../migrations/008_environments_lab.sql"))
            .unwrap();
        crate::database::ensure_environment_execution_columns(&conn).unwrap();
        conn
    }

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "palinex_env_reconstruct_{label}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn run_git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .status()
            .expect("git");
        assert!(status.success(), "git {:?} failed", args);
    }

    fn commit_with_date(
        dir: &Path,
        file: &str,
        content: &str,
        message: &str,
        date: &str,
    ) -> String {
        if let Some(parent) = dir.join(file).parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(dir.join(file), content).unwrap();
        run_git(dir, &["add", file]);
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["commit", "-q", "-m", message])
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .status()
            .expect("commit");
        assert!(status.success());
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn seed_environment(conn: &Connection, repo_dir: &Path, objective: &str) -> (i64, String) {
        conn.execute(
            "INSERT INTO projects (id, name, root_path, primary_language, manifests_json, created_at, updated_at)
             VALUES (1, 'secret-project-name', ?1, 'Rust', '[\"Cargo.toml\"]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            params![repo_dir.display().to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, source_name, project_id, title, primary_model, started_at, tool_call_count)
             VALUES ('sess-secret-123', 'claude_code', 1, 'Fix parser', 'claude-opus-5-5', '2026-01-03T00:00:00Z', 3)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events (session_id, seq, timestamp, role, event_type, tool_name, content) VALUES
                ('sess-secret-123', 1, '2026-01-03T00:00:01Z', 'user', 'message', NULL, ?1),
                ('sess-secret-123', 2, '2026-01-03T00:00:02Z', 'assistant', 'tool_use', 'Edit', '{\"file_path\":\"src/lib.rs\"}'),
                ('sess-secret-123', 3, '2026-01-03T00:00:03Z', 'assistant', 'tool_use', 'Bash', '{\"command\":\"cargo test\"}')",
            params![objective],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO tool_calls (session_id, event_seq, tool_name, is_error, timestamp)
             VALUES ('sess-secret-123', 3, 'Bash', 0, '2026-01-03T00:00:03Z')",
            [],
        )
        .unwrap();
        let response = discover_and_upsert(conn).unwrap();
        assert!(response.summary.discovered_candidates >= 1);
        let rows = list_environments(conn, None).unwrap();
        let row = rows.first().unwrap();
        (row.id, row.base_commit.clone().unwrap_or_default())
    }

    #[test]
    fn preflight_validates_commit_and_reports_execution_mode() {
        let dir = temp_dir("preflight");
        run_git(&dir, &["init", "-q"]);
        run_git(&dir, &["config", "user.email", "fixture@example.test"]);
        run_git(&dir, &["config", "user.name", "Fixture"]);
        let before = commit_with_date(
            &dir,
            "Cargo.toml",
            "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\n",
            "before",
            "2026-01-01T10:00:00Z",
        );
        let _after = commit_with_date(
            &dir,
            "src/lib.rs",
            "pub fn x() {}\n",
            "after",
            "2026-01-05T10:00:00Z",
        );
        let conn = test_db();
        let (id, base) =
            seed_environment(&conn, &dir, "Add parser test and fix failing cargo test.");
        assert_eq!(base, before);

        let result = run_preflight(
            &conn,
            id,
            &PreflightRequest {
                base_commit: Some(before.clone()),
                verify_cmd: Some("cargo test".to_string()),
            },
        )
        .unwrap()
        .unwrap();
        assert!(result.repo_available);
        assert!(result.commit_valid);
        assert!(result.commit_error.is_none());
        assert!(result.verify_cmd_configured);
        assert!(result.ready);
        assert!(!result.executes_untrusted_code_on_host);
        assert!(
            result.execution_mode == EXECUTION_MODE_DOCKER
                || result.execution_mode == EXECUTION_MODE_BUILT_IN
        );
        assert_eq!(
            result.execution_mode == EXECUTION_MODE_DOCKER,
            result.docker_available
        );

        let invalid = run_preflight(
            &conn,
            id,
            &PreflightRequest {
                base_commit: Some("0".repeat(40)),
                verify_cmd: Some("cargo test".to_string()),
            },
        )
        .unwrap()
        .unwrap();
        assert!(!invalid.commit_valid);
        assert!(!invalid.ready);
        assert!(invalid.commit_error.is_some());

        // PATCH updates selected fields and refreshes checklist.
        let updated = update_environment(
            &conn,
            id,
            &UpdateEnvironmentRequest {
                base_commit: Some(before.clone()),
                verify_cmd: Some("cargo test --all".to_string()),
                status: Some("ready".to_string()),
                spec_json: None,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(updated.status, "ready");
        assert_eq!(updated.verify_cmd.as_deref(), Some("cargo test --all"));
        assert_eq!(updated.base_commit.as_deref(), Some(before.as_str()));

        let detail = get_environment_detail(&conn, id).unwrap().unwrap();
        assert!(!detail.candidate_commits.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn manifest_export_is_redacted_and_has_no_pii() {
        let dir = temp_dir("export");
        run_git(&dir, &["init", "-q"]);
        run_git(&dir, &["config", "user.email", "fixture@example.test"]);
        run_git(&dir, &["config", "user.name", "Fixture"]);
        let _before = commit_with_date(
            &dir,
            "Cargo.toml",
            "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\n",
            "before",
            "2026-01-01T10:00:00Z",
        );
        let _after = commit_with_date(
            &dir,
            "src/lib.rs",
            "pub fn x() {}\n",
            "after",
            "2026-01-05T10:00:00Z",
        );
        let conn = test_db();
        let objective = "Fix parser for alice@example.com in /home/alice/secret-project-name using token sk-test1234567890abcdef1234567890";
        let (id, _base) = seed_environment(&conn, &dir, objective);
        let manifest = export_manifest(&conn, id).unwrap().unwrap();
        let text = serde_json::to_string(&manifest).unwrap();
        assert!(!text.contains("alice@example.com"));
        assert!(!text.contains("secret-project-name"));
        assert!(!text.contains("sk-test1234567890abcdef1234567890"));
        assert!(!text.contains("alice/secret-project"));
        assert!(!text.contains(&dir.display().to_string()));
        assert!(!text.contains("sess-secret-123"));
        assert_eq!(manifest["manifest_version"], ENVIRONMENTS_SCHEMA_VERSION);
        assert_eq!(manifest["origin"], "reconstructed");
        assert_eq!(manifest["origin_label"], "Reconstructed");
        assert!(manifest["benchmark_task_draft"].is_object());
        assert!(
            manifest["redaction"]["total_replacements"]
                .as_u64()
                .unwrap_or(0)
                > 0
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn manual_verified_status_is_rejected() {
        let dir = temp_dir("verified_reject");
        run_git(&dir, &["init", "-q"]);
        run_git(&dir, &["config", "user.email", "fixture@example.test"]);
        run_git(&dir, &["config", "user.name", "Fixture"]);
        let _before = commit_with_date(
            &dir,
            "Cargo.toml",
            "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\n",
            "before",
            "2026-01-01T10:00:00Z",
        );
        let _after = commit_with_date(
            &dir,
            "src/lib.rs",
            "pub fn x() {}\n",
            "after",
            "2026-01-05T10:00:00Z",
        );
        let conn = test_db();
        let (id, _base) =
            seed_environment(&conn, &dir, "Add parser test and fix failing cargo test.");

        // Manual PATCH with status=verified must be rejected outright.
        for raw in ["verified", "Verified", " VERIFIED "] {
            let err = update_environment(
                &conn,
                id,
                &UpdateEnvironmentRequest {
                    base_commit: None,
                    verify_cmd: None,
                    status: Some(raw.to_string()),
                    spec_json: None,
                },
            )
            .unwrap_err();
            assert!(
                err.to_string().contains(
                    "verified status can only be granted by fail-to-pass execution verification"
                ),
                "unexpected error: {err}"
            );
        }

        // No change may be applied when the request is rejected.
        let record = get_environment(&conn, id).unwrap().unwrap();
        assert_ne!(record.status, "verified");
        assert!(!record.fail_to_pass_verified);
        assert!(record.last_verified_at.is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn editing_base_commit_or_verify_cmd_invalidates_prior_verification() {
        let dir = temp_dir("verified_invalidate");
        run_git(&dir, &["init", "-q"]);
        run_git(&dir, &["config", "user.email", "fixture@example.test"]);
        run_git(&dir, &["config", "user.name", "Fixture"]);
        let before = commit_with_date(
            &dir,
            "Cargo.toml",
            "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\n",
            "before",
            "2026-01-01T10:00:00Z",
        );
        let after = commit_with_date(
            &dir,
            "src/lib.rs",
            "pub fn x() {}\n",
            "after",
            "2026-01-05T10:00:00Z",
        );
        let conn = test_db();
        let (id, base) =
            seed_environment(&conn, &dir, "Add parser test and fix failing cargo test.");
        assert_eq!(base, before);

        // Configure verify_cmd first (this changes verify_cmd, but nothing is
        // verified yet, so nothing needs downgrading).
        update_environment(
            &conn,
            id,
            &UpdateEnvironmentRequest {
                base_commit: Some(before.clone()),
                verify_cmd: Some("cargo test".to_string()),
                status: None,
                spec_json: None,
            },
        )
        .unwrap()
        .unwrap();

        // Simulate a successful fail-to-pass verification (as verify gate does).
        conn.execute(
            "UPDATE environments
             SET status = 'verified', fail_to_pass_verified = 1, last_verified_at = '2026-01-06T00:00:00Z'
             WHERE id = ?1",
            params![id],
        )
        .unwrap();

        // A no-op PATCH must keep the verification intact.
        let untouched = update_environment(
            &conn,
            id,
            &UpdateEnvironmentRequest {
                base_commit: Some(before.clone()),
                verify_cmd: Some("cargo test".to_string()),
                status: None,
                spec_json: None,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(untouched.status, "verified");
        assert!(untouched.fail_to_pass_verified);
        assert_eq!(
            untouched.last_verified_at.as_deref(),
            Some("2026-01-06T00:00:00Z")
        );

        // Changing base_commit invalidates the verification and downgrades status.
        let base_changed = update_environment(
            &conn,
            id,
            &UpdateEnvironmentRequest {
                base_commit: Some(after.clone()),
                verify_cmd: None,
                status: None,
                spec_json: None,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(base_changed.base_commit.as_deref(), Some(after.as_str()));
        assert!(
            !base_changed.fail_to_pass_verified,
            "base_commit edit must reset fail_to_pass_verified"
        );
        assert!(
            base_changed.last_verified_at.is_none(),
            "base_commit edit must clear last_verified_at"
        );
        assert_ne!(base_changed.status, "verified");
        assert_eq!(
            base_changed.status, "ready",
            "both base_commit and verify_cmd are set, so downgrade to ready"
        );

        // Re-verify, then change verify_cmd: verification must be invalidated again.
        conn.execute(
            "UPDATE environments
             SET status = 'verified', fail_to_pass_verified = 1, last_verified_at = '2026-01-07T00:00:00Z'
             WHERE id = ?1",
            params![id],
        )
        .unwrap();
        let verify_changed = update_environment(
            &conn,
            id,
            &UpdateEnvironmentRequest {
                base_commit: None,
                verify_cmd: Some("cargo test --all".to_string()),
                status: None,
                spec_json: None,
            },
        )
        .unwrap()
        .unwrap();
        assert!(
            !verify_changed.fail_to_pass_verified,
            "verify_cmd edit must reset fail_to_pass_verified"
        );
        assert!(
            verify_changed.last_verified_at.is_none(),
            "verify_cmd edit must clear last_verified_at"
        );
        assert_eq!(verify_changed.status, "ready");
        assert_eq!(
            verify_changed.verify_cmd.as_deref(),
            Some("cargo test --all")
        );

        // Pre-flight edits invalidate too: change base_commit back via preflight.
        conn.execute(
            "UPDATE environments
             SET status = 'verified', fail_to_pass_verified = 1, last_verified_at = '2026-01-08T00:00:00Z'
             WHERE id = ?1",
            params![id],
        )
        .unwrap();
        let preflight = run_preflight(
            &conn,
            id,
            &PreflightRequest {
                base_commit: Some(before.clone()),
                verify_cmd: Some("cargo test".to_string()),
            },
        )
        .unwrap()
        .unwrap();
        assert!(preflight.commit_valid);
        let invalidated = get_environment(&conn, id).unwrap().unwrap();
        assert!(
            !invalidated.fail_to_pass_verified,
            "preflight base_commit edit must reset fail_to_pass_verified"
        );
        assert!(invalidated.last_verified_at.is_none());
        assert_ne!(invalidated.status, "verified");
        let _ = fs::remove_dir_all(&dir);
    }
}
