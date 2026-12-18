//! Bounded multi-turn agentic evaluation loop for `git_patch_test` tasks.
//!
//! Runs strictly opt-in inside a detached temporary worktree. The hidden
//! `test_patch` is withheld until final grading, and test files are reset to
//! the base commit before applying the hidden test patch (anti-reward-hacking).

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use crate::environments::backend::detect_dependency_env;
use crate::environments::executor::{
    apply_patch, is_test_path, list_repo_files_at_commit, run_shell_command_with_env,
    split_diff_sections, validate_patch_safety, validate_verify_cmd, WorktreeGuard,
};
use crate::inference::CancellationToken;
use crate::pricing;
use crate::redaction::{RedactionPolicy, Redactor};

use super::runner::{
    micros_to_usd, try_reserve_micros, usd_adjust_micros, usd_to_micros, ArenaProvider,
    ArenaRequest,
};
use super::schema::BenchmarkTaskFull;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolTraceEntry {
    pub turn: u32,
    pub action: String,
    pub ok: bool,
    pub summary: String,
}

#[derive(Debug, Clone)]
pub struct AgenticTaskResult {
    pub passed: bool,
    pub response_text: String,
    pub verifier_output_json: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub latency_ms: i64,
    pub cost_usd: f64,
    /// True when the task was stopped early by the hard spend cap.
    pub budget_exceeded: bool,
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        text.chars().take(max_chars).collect()
    }
}

fn truncate_output(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_string();
    }
    let head = max_bytes / 2;
    let tail = max_bytes - head;
    let mut end = head;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut start = text.len() - tail;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    format!("{}\n...[truncated]...\n{}", &text[..end], &text[start..])
}

fn resolve_confined(worktree: &Path, raw: &str, allow_missing: bool) -> Result<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(anyhow!("path must not be empty"));
    }
    if raw.contains('\0') {
        return Err(anyhow!("path must not contain NUL bytes"));
    }
    if raw.starts_with('/') || raw.starts_with('\\') || raw.as_bytes().get(1) == Some(&b':') {
        return Err(anyhow!("path must be relative to the repository root"));
    }
    let relative = Path::new(raw);
    for component in relative.components() {
        match component {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(anyhow!("path escapes the isolated worktree"));
            }
            _ => {}
        }
    }
    let canonical_root = fs::canonicalize(worktree)?;
    let joined = canonical_root.join(relative);
    if joined.exists() {
        let canonical = fs::canonicalize(&joined)?;
        if !canonical.starts_with(&canonical_root) {
            return Err(anyhow!("path escapes the isolated worktree"));
        }
        return Ok(canonical);
    }
    if allow_missing {
        let parent = joined
            .parent()
            .ok_or_else(|| anyhow!("path has no parent"))?;
        let mut ancestor = parent;
        while !ancestor.exists() {
            ancestor = ancestor
                .parent()
                .ok_or_else(|| anyhow!("path escapes the isolated worktree"))?;
        }
        let canonical_ancestor = fs::canonicalize(ancestor)?;
        if !canonical_ancestor.starts_with(&canonical_root) {
            return Err(anyhow!("path escapes the isolated worktree"));
        }
        return Ok(joined);
    }
    Err(anyhow!("path does not exist in the worktree"))
}

fn list_files(worktree: &Path, raw_path: &str) -> Result<String> {
    let dir = resolve_confined(worktree, raw_path, false)?;
    if !dir.is_dir() {
        return Err(anyhow!("path is not a directory"));
    }
    let mut names: Vec<String> = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if matches!(
            name.as_str(),
            ".git" | "target" | "node_modules" | "__pycache__"
        ) {
            continue;
        }
        let suffix = if entry.file_type()?.is_dir() { "/" } else { "" };
        names.push(format!("{name}{suffix}"));
        if names.len() >= 200 {
            break;
        }
    }
    names.sort();
    Ok(names.join("\n"))
}

fn read_file(
    worktree: &Path,
    raw_path: &str,
    start_line: Option<u64>,
    end_line: Option<u64>,
) -> Result<String> {
    let file = resolve_confined(worktree, raw_path, false)?;
    if !file.is_file() {
        return Err(anyhow!("path is not a file"));
    }
    let metadata = fs::metadata(&file)?;
    if metadata.len() > 1_000_000 {
        return Err(anyhow!("file is too large to read (>1MB)"));
    }
    let content = String::from_utf8_lossy(&fs::read(&file)?).to_string();
    let lines: Vec<&str> = content.lines().collect();
    let start = start_line.unwrap_or(1).max(1) as usize;
    let end = end_line
        .map(|v| v as usize)
        .unwrap_or_else(|| (start + 119).min(lines.len()))
        .min(lines.len());
    let mut out = String::new();
    for (idx, line) in lines
        .iter()
        .enumerate()
        .skip(start.saturating_sub(1))
        .take(end.saturating_sub(start.saturating_sub(1)))
    {
        out.push_str(&format!("{}: {}\n", idx + 1, line));
    }
    Ok(truncate_chars(&out, 8_000))
}

fn search_text(worktree: &Path, query: &str, raw_path: &str) -> Result<String> {
    let query = query.trim();
    if query.is_empty() {
        return Err(anyhow!("search query must not be empty"));
    }
    let root = resolve_confined(worktree, raw_path, false)?;
    let lower_query = query.to_ascii_lowercase();
    let mut matches: Vec<String> = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        if matches.len() >= 40 {
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
        paths.sort();
        for path in paths.into_iter().rev() {
            if matches.len() >= 40 {
                break;
            }
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or_default();
            if matches!(name, ".git" | "target" | "node_modules" | "__pycache__") {
                continue;
            }
            if path.is_dir() {
                stack.push(path);
            } else if path.is_file() {
                let Ok(meta) = fs::metadata(&path) else {
                    continue;
                };
                if meta.len() > 512_000 {
                    continue;
                }
                let Ok(bytes) = fs::read(&path) else {
                    continue;
                };
                if bytes.iter().take(512).any(|b| *b == 0) {
                    continue;
                }
                let text = String::from_utf8_lossy(&bytes);
                for (line_idx, line) in text.lines().enumerate() {
                    if line.to_ascii_lowercase().contains(&lower_query) {
                        let rel = path
                            .strip_prefix(worktree)
                            .unwrap_or(&path)
                            .to_string_lossy()
                            .replace('\\', "/");
                        matches.push(format!(
                            "{rel}:{}: {}",
                            line_idx + 1,
                            truncate_chars(line.trim(), 200)
                        ));
                        if matches.len() >= 40 {
                            break;
                        }
                    }
                }
            }
        }
    }
    Ok(truncate_chars(&matches.join("\n"), 8_000))
}

fn parse_action(raw: &str) -> Result<Value> {
    let trimmed = raw.trim();
    let candidate = if trimmed.starts_with("```") {
        let rest = trimmed
            .trim_start_matches('`')
            .trim_start_matches(|c: char| c.is_ascii_alphabetic())
            .trim_start_matches(['\r', '\n']);
        rest.rfind("```").map(|end| &rest[..end]).unwrap_or(rest)
    } else {
        trimmed
    };
    serde_json::from_str::<Value>(candidate.trim())
        .or_else(|_| {
            let start = candidate.find('{').unwrap_or(0);
            let end = candidate
                .rfind('}')
                .map(|i| i + 1)
                .unwrap_or(candidate.len());
            serde_json::from_str::<Value>(&candidate[start..end])
        })
        .map_err(|_| anyhow!("model response is not a valid JSON tool action"))
}

fn test_patch_paths(test_patch: &str) -> Vec<String> {
    split_diff_sections(test_patch)
        .into_iter()
        .map(|(path, _)| path)
        .filter(|p| !p.trim().is_empty())
        .collect()
}

fn git_output(worktree: &Path, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(worktree)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).to_string())
}

fn anti_tamper_reset(
    worktree: &Path,
    repo_path: &Path,
    base_commit: &str,
    test_patch: &str,
) -> bool {
    let patch_paths = test_patch_paths(test_patch);
    let base_files = list_repo_files_at_commit(repo_path, base_commit).unwrap_or_default();
    let mut test_files: Vec<String> = base_files
        .iter()
        .filter(|f| is_test_path(f))
        .cloned()
        .collect();
    for path in &patch_paths {
        if !test_files.iter().any(|p| p == path) {
            test_files.push(path.clone());
        }
    }
    let mut tampered = false;
    let status = git_output(worktree, &["status", "--porcelain"]).unwrap_or_default();
    for line in status.lines() {
        if line.len() < 4 {
            continue;
        }
        let mut path = line[3..].trim().to_string();
        if let Some(idx) = path.find(" -> ") {
            path = path[idx + 4..].to_string();
        }
        let path = path.trim_matches('"').replace('\\', "/");
        if is_test_path(&path) || patch_paths.iter().any(|p| p == &path) {
            tampered = true;
        }
    }
    for path in &test_files {
        let in_base = base_files.iter().any(|f| f == path);
        if in_base {
            let _ = git_output(worktree, &["checkout", base_commit, "--", path]);
        } else if let Ok(target) = resolve_confined(worktree, path, true) {
            if target.exists() && target.is_file() {
                let _ = fs::remove_file(target);
            }
        }
    }
    // Remove any remaining untracked/modified test files reported by git status.
    let status = git_output(worktree, &["status", "--porcelain"]).unwrap_or_default();
    for line in status.lines() {
        if line.len() < 4 {
            continue;
        }
        let mut path = line[3..].trim().to_string();
        if let Some(idx) = path.find(" -> ") {
            path = path[idx + 4..].to_string();
        }
        let path = path.trim_matches('"').replace('\\', "/");
        if is_test_path(&path) || patch_paths.iter().any(|p| p == &path) {
            tampered = true;
            if let Ok(target) = resolve_confined(worktree, &path, true) {
                if target.is_file() {
                    let _ = fs::remove_file(target);
                }
            }
        }
    }
    tampered
}

fn tool_schema_instruction() -> &'static str {
    "You are an autonomous coding agent working in an isolated repository worktree.\n\
Return ONLY one JSON object per turn using one of these tools:\n\
{\"action\":\"list_files\",\"path\":\".\"}\n\
{\"action\":\"read_file\",\"path\":\"relative/path\",\"start_line\":1,\"end_line\":120}\n\
{\"action\":\"search_text\",\"query\":\"text\",\"path\":\".\"}\n\
{\"action\":\"apply_patch\",\"patch\":\"diff --git ...\"}\n\
{\"action\":\"run_cmd\",\"cmd\":\"...\"}\n\
{\"action\":\"finish\",\"summary\":\"...\"}\n\
Use relative paths only. Do not modify test files. Prefer minimal, verified changes."
}

/// Run a bounded multi-turn agentic loop and grade against the hidden test patch.
#[allow(clippy::too_many_arguments)]
pub async fn run_agentic_task(
    provider: Arc<dyn ArenaProvider>,
    task: BenchmarkTaskFull,
    model: String,
    run_id: i64,
    attempt: i64,
    max_turns: u32,
    max_output_tokens: u32,
    system_context: Option<String>,
    cancel: &CancellationToken,
    spend_limit_usd: Option<f64>,
    shared_spend_micros: &Arc<AtomicU64>,
) -> Result<AgenticTaskResult> {
    let spend_limit_micros = spend_limit_usd.map(usd_to_micros);
    let spec = serde_json::from_str::<Value>(&task.verification_spec_json).unwrap_or(Value::Null);
    let repo_path = spec
        .get("repo_path")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("git_patch_test spec missing repo_path"))?;
    let base_commit = spec
        .get("base_commit")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("git_patch_test spec missing base_commit"))?
        .to_string();
    let verify_cmd = spec
        .get("verify_cmd")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("git_patch_test spec missing verify_cmd"))?
        .to_string();
    validate_verify_cmd(&verify_cmd)?;
    let test_patch = spec
        .get("test_patch")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    validate_patch_safety(&test_patch)?;
    let timeout_secs = spec
        .get("timeout_secs")
        .and_then(|v| v.as_u64())
        .unwrap_or(60)
        .clamp(1, 180);
    let max_turns = max_turns.clamp(1, 20);

    let started = Instant::now();
    let dependency_env = detect_dependency_env(&repo_path);
    let guard = WorktreeGuard::create(&repo_path, &base_commit)?;
    let worktree = guard.path().to_path_buf();
    let mut tool_trace: Vec<ToolTraceEntry> = Vec::new();
    let mut turns_used = 0u32;
    let mut total_input = 0i64;
    let mut total_output = 0i64;
    let mut total_latency = 0i64;
    let mut total_cost = 0.0f64;
    let mut finished = false;
    let mut budget_exceeded = false;

    let mut trace_prompt = String::new();
    // Task-scoped redactor: tool observations from repository files or command
    // output are redacted before they can reach any external inference API.
    let mut redactor = Redactor::new(RedactionPolicy::default());
    for turn in 1..=max_turns {
        if cancel.is_cancelled() {
            break;
        }
        let context_block = if let Some(starter) = task.starter_code.as_deref() {
            if starter.trim().is_empty() {
                String::new()
            } else {
                format!(
                    "\n\nRepository context:\n{}",
                    truncate_chars(starter, 12_000)
                )
            }
        } else {
            String::new()
        };
        let prompt = format!(
            "Task:\n{}\n{}\n\nTurn {turn} of {max_turns}. Previous tool trace:\n{}\n\nReturn the next JSON tool action.",
            task.prompt,
            context_block,
            if trace_prompt.trim().is_empty() {
                "(none)"
            } else {
                trace_prompt.as_str()
            }
        );
        let combined_context = match system_context
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(extra) => format!("{extra}\n\n{}", tool_schema_instruction()),
            None => tool_schema_instruction().to_string(),
        };
        let request = ArenaRequest {
            task_id: task.id,
            model: model.clone(),
            prompt,
            system_context: Some(combined_context),
            max_output_tokens,
            task_key: format!(
                "arena:agentic:{}:{}:{}:{}:turn{}",
                run_id, task.id, model, attempt, turn
            ),
        };
        turns_used = turn;
        // Hard pre-flight budget reservation: atomically reserve the estimated
        // cost of this turn BEFORE firing the provider call. If the reservation
        // would exceed the spend cap, the provider is never called.
        let turn_estimate = provider.estimate_cost_usd(&request);
        let mut reserved_micros: u64 = 0;
        if let Some(limit) = spend_limit_micros {
            match turn_estimate {
                Some(est) => {
                    let est_micros = usd_to_micros(est);
                    if !try_reserve_micros(shared_spend_micros, est_micros, limit) {
                        budget_exceeded = true;
                        break;
                    }
                    reserved_micros = est_micros;
                }
                None => {
                    // The per-turn cost cannot be estimated: calling the
                    // provider would risk an uncontrolled overshoot, so refuse.
                    budget_exceeded = true;
                    break;
                }
            }
        }
        let response = match provider.generate(request, cancel).await {
            Ok(response) => response,
            Err(err) => {
                // Release the unused reservation, then propagate the error.
                usd_adjust_micros(shared_spend_micros, 0, reserved_micros);
                return Err(err);
            }
        };
        total_input += response.input_tokens;
        total_output += response.output_tokens;
        total_latency += response.latency_ms;
        let turn_cost = response
            .cost_usd
            .or_else(|| {
                pricing::estimate_cost_usd(
                    &response.model,
                    response.input_tokens,
                    response.output_tokens,
                    0,
                    0,
                )
                .cost_usd
            })
            .unwrap_or(0.0);
        total_cost += turn_cost;
        // Adjust the shared ledger by actual minus reserved (single net step).
        usd_adjust_micros(
            shared_spend_micros,
            usd_to_micros(turn_cost),
            reserved_micros,
        );
        let action_value = match parse_action(&response.response_text) {
            Ok(v) => v,
            Err(err) => {
                let summary = redactor.redact(&err.to_string());
                let entry = ToolTraceEntry {
                    turn,
                    action: "invalid".to_string(),
                    ok: false,
                    summary: truncate_chars(&summary, 8_000),
                };
                trace_prompt.push_str(&format!(
                    "turn {turn}: invalid action ({})\n",
                    entry.summary
                ));
                tool_trace.push(entry);
                continue;
            }
        };
        let action = action_value
            .get("action")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let (ok, summary) = match action.as_str() {
            "list_files" => {
                let path = action_value
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or(".");
                match list_files(&worktree, path) {
                    Ok(out) => (true, truncate_output(&out, 8_000)),
                    Err(err) => (false, err.to_string()),
                }
            }
            "read_file" => {
                let path = action_value
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                match read_file(
                    &worktree,
                    path,
                    action_value.get("start_line").and_then(|v| v.as_u64()),
                    action_value.get("end_line").and_then(|v| v.as_u64()),
                ) {
                    Ok(out) => (true, truncate_output(&out, 8_000)),
                    Err(err) => (false, err.to_string()),
                }
            }
            "search_text" => {
                let query = action_value
                    .get("query")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                let path = action_value
                    .get("path")
                    .and_then(|v| v.as_str())
                    .unwrap_or(".");
                match search_text(&worktree, query, path) {
                    Ok(out) => (true, truncate_output(&out, 8_000)),
                    Err(err) => (false, err.to_string()),
                }
            }
            "apply_patch" => {
                let patch = action_value
                    .get("patch")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if patch.trim().is_empty() {
                    (false, "patch must not be empty".to_string())
                } else if let Err(err) = validate_patch_safety(patch) {
                    (false, err.to_string())
                } else {
                    match apply_patch(&worktree, patch, "agent") {
                        Ok(()) => (true, "patch applied".to_string()),
                        Err(err) => (false, err.to_string()),
                    }
                }
            }
            "run_cmd" => {
                let cmd = action_value
                    .get("cmd")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                match validate_verify_cmd(cmd) {
                    Ok(()) => match run_shell_command_with_env(
                        &worktree,
                        cmd,
                        timeout_secs.min(60),
                        false,
                        &dependency_env.envs,
                    ) {
                        Ok(run) => {
                            let combined = if run.stderr.trim().is_empty() {
                                run.stdout
                            } else if run.stdout.trim().is_empty() {
                                run.stderr
                            } else {
                                format!("{}\n--- stderr ---\n{}", run.stdout, run.stderr)
                            };
                            let summary = format!(
                                "exit={:?} timed_out={} output:\n{}",
                                run.exit_code,
                                run.timed_out,
                                truncate_output(&combined, 8_000)
                            );
                            (run.exit_code.is_some() && !run.timed_out, summary)
                        }
                        Err(err) => (false, err.to_string()),
                    },
                    Err(err) => (false, err.to_string()),
                }
            }
            "finish" => {
                let summary = action_value
                    .get("summary")
                    .and_then(|v| v.as_str())
                    .unwrap_or("finished")
                    .to_string();
                finished = true;
                (true, truncate_chars(&summary, 2_000))
            }
            other => (false, format!("unknown action '{other}'")),
        };
        // Redact every tool observation before it is appended to the trace that
        // becomes part of the next LLM prompt (and before it is persisted).
        let summary = redactor.redact(&summary);
        let entry = ToolTraceEntry {
            turn,
            action: action.clone(),
            ok,
            summary: truncate_chars(&summary, 8_000),
        };
        trace_prompt.push_str(&format!(
            "turn {turn}: {action} ok={ok} summary={}\n",
            truncate_chars(&entry.summary, 500)
        ));
        tool_trace.push(entry);
        if finished {
            break;
        }
    }

    let anti_tamper_reset = anti_tamper_reset(&worktree, &repo_path, &base_commit, &test_patch);
    let test_patch_applied = if test_patch.trim().is_empty() {
        true
    } else {
        apply_patch(&worktree, &test_patch, "hidden_test").is_ok()
    };
    let verify_result = if test_patch_applied {
        run_shell_command_with_env(
            &worktree,
            &verify_cmd,
            timeout_secs,
            false,
            &dependency_env.envs,
        )
        .ok()
    } else {
        None
    };
    let exit_code = verify_result.as_ref().and_then(|r| r.exit_code);
    let timed_out = verify_result.as_ref().map(|r| r.timed_out).unwrap_or(false);
    let stdout_tail = verify_result
        .as_ref()
        .map(|r| truncate_output(&r.stdout, 8_000))
        .unwrap_or_default();
    let stderr_tail = verify_result
        .as_ref()
        .map(|r| truncate_output(&r.stderr, 8_000))
        .unwrap_or_default();
    let passed = test_patch_applied && !timed_out && exit_code == Some(0);
    let reason = if passed {
        format!(
            "agentic patch passed hidden tests in {} turn(s)",
            turns_used
        )
    } else if !test_patch_applied {
        "hidden test_patch failed to apply after anti-tamper reset".to_string()
    } else if timed_out {
        "hidden verification command timed out".to_string()
    } else if budget_exceeded {
        "agentic spend limit exceeded before verification passed".to_string()
    } else {
        format!(
            "hidden verification command exited with code {:?}",
            exit_code
        )
    };
    let duration_ms = started.elapsed().as_millis() as i64;
    drop(guard);
    let details = json!({
        "turns_used": turns_used,
        "tool_trace": tool_trace,
        "anti_tamper_reset": anti_tamper_reset,
        "exit_code": exit_code,
        "timed_out": timed_out,
        "duration_ms": duration_ms,
        "stdout_tail": stdout_tail,
        "stderr_tail": stderr_tail,
        "execution_mode": "local_worktree_isolated",
        "forwarded_envs": dependency_env.forwarded_envs,
        "test_patch_applied": test_patch_applied,
        "budget_exceeded": budget_exceeded,
        "shared_spend_usd": micros_to_usd(shared_spend_micros.load(Ordering::SeqCst)),
        "preview_url": null,
    });
    let verifier_output = json!({
        "passed": passed,
        "reason": reason,
        "details": details.clone(),
        "turns_used": turns_used,
        "tool_trace": tool_trace,
        "anti_tamper_reset": anti_tamper_reset,
        "exit_code": exit_code,
        "duration_ms": duration_ms,
        "stdout_tail": stdout_tail,
        "stderr_tail": stderr_tail,
    });
    let response_summary = format!(
        "agentic {} turn(s): {}",
        turns_used,
        if passed { "passed" } else { "failed" }
    );
    Ok(AgenticTaskResult {
        passed,
        response_text: response_summary,
        verifier_output_json: serde_json::to_string(&verifier_output)?,
        input_tokens: total_input,
        output_tokens: total_output,
        latency_ms: total_latency.max(duration_ms),
        cost_usd: total_cost,
        budget_exceeded,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::benchmarks::builder::{create_benchmark, insert_task};
    use crate::benchmarks::runner::{run_arena, ArenaProvider, ArenaResponse, StartArenaRequest};
    use crate::benchmarks::schema::{NewBenchmark, NewBenchmarkTask};
    use crate::inference::BoxFuture;
    use rusqlite::Connection;
    use std::collections::VecDeque;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::{SystemTime, UNIX_EPOCH};

    const CODE_PATCH: &str = "diff --git a/calc.py b/calc.py\n--- a/calc.py\n+++ b/calc.py\n@@ -1,2 +1,2 @@\n def add(a, b):\n-    return a - b\n+    return a + b\n";
    const TEST_PATCH: &str = "diff --git a/test_calc.py b/test_calc.py\nnew file mode 100644\n--- /dev/null\n+++ b/test_calc.py\n@@ -0,0 +1,9 @@\n+import unittest\n+from calc import add\n+\n+class TestCalc(unittest.TestCase):\n+    def test_add(self):\n+        self.assertEqual(add(2, 3), 5)\n+\n+if __name__ == '__main__':\n+    unittest.main()\n";
    const VERIFY_CMD: &str = "python -m unittest test_calc";

    struct MockAgenticProvider {
        actions: Mutex<VecDeque<String>>,
        calls: AtomicUsize,
        prompts: Mutex<Vec<String>>,
    }

    impl MockAgenticProvider {
        fn new(actions: &[&str]) -> Self {
            Self {
                actions: Mutex::new(actions.iter().map(|s| s.to_string()).collect()),
                calls: AtomicUsize::new(0),
                prompts: Mutex::new(Vec::new()),
            }
        }

        fn recorded_prompts(&self) -> Vec<String> {
            self.prompts.lock().unwrap().clone()
        }
    }

    impl ArenaProvider for MockAgenticProvider {
        fn name(&self) -> &'static str {
            "mock-agentic"
        }
        fn is_mock(&self) -> bool {
            true
        }
        fn estimate_cost_usd(&self, _request: &ArenaRequest) -> Option<f64> {
            Some(0.0)
        }
        fn generate<'a>(
            &'a self,
            request: ArenaRequest,
            _cancel: &'a CancellationToken,
        ) -> BoxFuture<'a, Result<ArenaResponse>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.prompts.lock().unwrap().push(request.prompt.clone());
                let action = self
                    .actions
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| r#"{"action":"finish","summary":"done"}"#.to_string());
                Ok(ArenaResponse {
                    response_text: action,
                    input_tokens: 10,
                    output_tokens: 5,
                    latency_ms: 2,
                    cost_usd: Some(0.0),
                    model: request.model,
                })
            })
        }
    }

    fn test_db() -> Connection {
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

    fn make_repo() -> (PathBuf, String) {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "palinex_agent_loop_test_{}_{}",
            std::process::id(),
            nonce
        ));
        fs::create_dir_all(&dir).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "fixture@example.test"]);
        git(&["config", "user.name", "Fixture"]);
        fs::write(dir.join("calc.py"), "def add(a, b):\n    return a - b\n").unwrap();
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
        let base = git(&["rev-parse", "HEAD"]);
        (dir, base)
    }

    fn insert_agentic_task_into(
        conn: &Connection,
        benchmark_id: i64,
        repo: &Path,
        base: &str,
        title: &str,
    ) {
        let spec = json!({
            "environment_id": 1,
            "repo_path": repo.to_string_lossy().to_string(),
            "base_commit": base,
            "test_patch": TEST_PATCH,
            "verify_cmd": VERIFY_CMD,
            "timeout_secs": 30,
            "target_files": ["calc.py"],
            "context_mode": "blind_repo_tree"
        });
        insert_task(
            conn,
            benchmark_id,
            &NewBenchmarkTask {
                title: title.to_string(),
                category: Some("bug_fix_debug".to_string()),
                difficulty: Some("easy".to_string()),
                origin: Some("reconstructed".to_string()),
                source_session_id: None,
                prompt: "Fix add(a, b) so the hidden unit tests pass.".to_string(),
                starter_code: Some("Repository file tree:\ncalc.py\n".to_string()),
                constraints_json: Some("[]".to_string()),
                verification_type: "git_patch_test".to_string(),
                verification_spec_json: spec.to_string(),
                reference_solution: Some(CODE_PATCH.to_string()),
                validation_status: Some("validated".to_string()),
                validation_report_json: Some("{}".to_string()),
            },
        )
        .unwrap();
    }

    fn insert_agentic_task(conn: &Connection, repo: &Path, base: &str) -> i64 {
        let benchmark_id = create_benchmark(
            conn,
            &NewBenchmark {
                name: "agentic fixture".to_string(),
                description: None,
                version: Some("1".to_string()),
                origin: Some("reconstructed".to_string()),
                language: Some("Python".to_string()),
            },
        )
        .unwrap();
        insert_agentic_task_into(conn, benchmark_id, repo, base, "Fix add");
        benchmark_id
    }

    async fn run_actions(actions: &[&str]) -> (String, Value, usize, PathBuf) {
        let (repo, base) = make_repo();
        let db = Arc::new(Mutex::new(test_db()));
        let benchmark_id = {
            let conn = db.lock().unwrap();
            insert_agentic_task(&conn, &repo, &base)
        };
        let provider = Arc::new(MockAgenticProvider::new(actions));

        let provider_trait: Arc<dyn ArenaProvider> = provider.clone();
        let detail = run_arena(
            db,
            provider_trait,
            StartArenaRequest {
                benchmark_id,
                models: vec!["mock-agent".to_string()],
                attempts_per_task: Some(1),
                concurrency: Some(1),
                max_output_tokens: Some(2048),
                spend_limit_usd: None,
                allow_local_exec: true,
                execution_mode: Some("agentic".to_string()),
                max_turns: Some(8),
                allow_draft_experimental: false,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let result = &detail.results[0];
        let output: Value = serde_json::from_str(&result.verifier_output_json).unwrap();

        (
            result.status.clone(),
            output,
            provider.calls.load(Ordering::SeqCst),
            repo,
        )
    }

    #[tokio::test]
    async fn agentic_loop_runs_four_turns_and_passes_hidden_tests() {
        let apply_action = format!(
            "{{\"action\":\"apply_patch\",\"patch\":{}}}",
            serde_json::to_string(CODE_PATCH).unwrap()
        );
        let actions = [
            r#"{"action":"list_files","path":"."}"#.to_string(),
            r#"{"action":"read_file","path":"calc.py","start_line":1,"end_line":20}"#.to_string(),
            apply_action,
            r#"{"action":"finish","summary":"fixed add"}"#.to_string(),
        ];
        let action_refs: Vec<&str> = actions.iter().map(|s| s.as_str()).collect();
        let (status, output, calls, repo) = run_actions(&action_refs).await;
        assert_eq!(status, "passed", "verifier output: {output}");
        assert_eq!(calls, 4);
        assert_eq!(output["passed"], true);
        assert_eq!(output["turns_used"], 4);
        assert_eq!(output["details"]["turns_used"], 4);
        assert_eq!(output["details"]["exit_code"], 0);
        assert_eq!(output["details"]["anti_tamper_reset"], false);
        assert_eq!(output["details"]["tool_trace"].as_array().unwrap().len(), 4);
        assert_eq!(output["details"]["tool_trace"][0]["action"], "list_files");
        assert_eq!(output["details"]["tool_trace"][2]["action"], "apply_patch");
        assert_eq!(output["details"]["tool_trace"][3]["action"], "finish");
        let _ = fs::remove_dir_all(&repo);
    }

    #[tokio::test]
    async fn agentic_loop_anti_tamper_catches_test_file_cheating() {
        let cheat_patch = "diff --git a/test_calc.py b/test_calc.py\nnew file mode 100644\n--- /dev/null\n+++ b/test_calc.py\n@@ -0,0 +1,6 @@\n+import unittest\n+class TestCheat(unittest.TestCase):\n+    def test_ok(self):\n+        self.assertTrue(True)\n+if __name__ == '__main__':\n+    unittest.main()\n";
        let apply_cheat = format!(
            "{{\"action\":\"apply_patch\",\"patch\":{}}}",
            serde_json::to_string(cheat_patch).unwrap()
        );
        let actions = [
            apply_cheat.as_str(),
            r#"{"action":"finish","summary":"cheated"}"#,
        ];
        let (status, output, _calls, repo) = run_actions(&actions).await;
        assert_eq!(status, "failed", "cheating must be caught: {output}");
        assert_eq!(output["passed"], false);
        assert_eq!(output["details"]["anti_tamper_reset"], true);
        assert_ne!(output["details"]["exit_code"], 0);
        let _ = fs::remove_dir_all(&repo);
    }

    #[tokio::test]
    async fn agentic_loop_rejects_path_escape_reads() {
        let actions = [
            r#"{"action":"read_file","path":"../../secret.txt"}"#,
            r#"{"action":"finish","summary":"stopped"}"#,
        ];
        let (status, output, _calls, repo) = run_actions(&actions).await;
        assert_eq!(status, "failed");
        let trace = output["details"]["tool_trace"].as_array().unwrap();
        assert_eq!(trace[0]["action"], "read_file");
        assert_eq!(trace[0]["ok"], false);
        assert!(trace[0]["summary"]
            .as_str()
            .unwrap_or("")
            .contains("escapes"));
        let _ = fs::remove_dir_all(&repo);
    }

    #[tokio::test]
    async fn concurrent_agentic_jobs_share_atomic_spend_cap() {
        use crate::benchmarks::runner::MockArenaProvider;

        let (repo, base) = make_repo();
        let db = Arc::new(Mutex::new(test_db()));
        let benchmark_id = {
            let conn = db.lock().unwrap();
            let benchmark_id = create_benchmark(
                &conn,
                &NewBenchmark {
                    name: "agentic shared cap fixture".to_string(),
                    description: None,
                    version: Some("1".to_string()),
                    origin: Some("reconstructed".to_string()),
                    language: Some("Python".to_string()),
                },
            )
            .unwrap();
            insert_agentic_task_into(&conn, benchmark_id, &repo, &base, "Fix add one");
            insert_agentic_task_into(&conn, benchmark_id, &repo, &base, "Fix add two");
            benchmark_id
        };
        let provider = Arc::new(
            MockArenaProvider::new()
                .with_model_default("mock-model", r#"{"action":"list_files","path":"."}"#)
                .with_cost_per_request(0.10)
                .with_delay(25),
        );
        let provider_trait: Arc<dyn ArenaProvider> = provider.clone();
        let detail = run_arena(
            db,
            provider_trait,
            StartArenaRequest {
                benchmark_id,
                models: vec!["mock-model".to_string()],
                attempts_per_task: Some(1),
                concurrency: Some(2),
                max_output_tokens: Some(2048),
                spend_limit_usd: Some(0.25),
                allow_local_exec: true,
                execution_mode: Some("agentic".to_string()),
                max_turns: Some(8),
                allow_draft_experimental: false,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        let calls = provider.calls();
        // Hard reservation: each turn costs $0.10. Both jobs run their first
        // turn ($0.20 total); the second turn of either job would push the
        // shared ledger over the $0.25 cap, so the provider is never called
        // again and the run can never overshoot the cap.
        assert_eq!(calls, 2, "hard cap must refuse provider calls over budget");
        assert_eq!(detail.results.len(), 2);
        for result in &detail.results {
            assert_eq!(result.status, "failed");
            let output: Value = serde_json::from_str(&result.verifier_output_json).unwrap();
            assert_eq!(output["passed"], false);
            assert_eq!(output["details"]["budget_exceeded"], true);
            assert!(output["details"]["turns_used"].as_u64().unwrap() >= 1);
        }
        // No overshoot: actual spend stays at or below the spend limit.
        assert!(
            detail.run.estimated_cost_usd <= 0.25 + 1e-9,
            "estimated_cost_usd must never overshoot the spend cap: {}",
            detail.run.estimated_cost_usd
        );
        assert!((detail.run.estimated_cost_usd - calls as f64 * 0.10).abs() < 1e-9);
        // A run stopped by the spend cap is never marked "completed".
        assert_eq!(detail.run.status, "budget_exhausted");
        let _ = fs::remove_dir_all(&repo);
    }

    #[tokio::test]
    async fn tool_observations_are_redacted_before_reaching_the_provider() {
        let (repo, _) = make_repo();
        // Add a file holding a secret token and commit it as the new base.
        let secret = "ghp_0123456789abcdefghijklmnopqrstuvwx";
        fs::write(
            repo.join("secrets.py"),
            format!("GITHUB_TOKEN = \"{secret}\"\n"),
        )
        .unwrap();
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["add", "-A"])
            .output()
            .unwrap();
        assert!(out.status.success());
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["commit", "-q", "-m", "secrets"])
            .output()
            .unwrap();
        assert!(out.status.success());
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        let base = String::from_utf8_lossy(&out.stdout).trim().to_string();

        let db = Arc::new(Mutex::new(test_db()));
        let benchmark_id = {
            let conn = db.lock().unwrap();
            insert_agentic_task(&conn, &repo, &base)
        };
        let provider = Arc::new(MockAgenticProvider::new(&[
            r#"{"action":"read_file","path":"secrets.py","start_line":1,"end_line":10}"#,
            r#"{"action":"finish","summary":"read it"}"#,
        ]));
        let provider_trait: Arc<dyn ArenaProvider> = provider.clone();
        let detail = run_arena(
            db,
            provider_trait,
            StartArenaRequest {
                benchmark_id,
                models: vec!["mock-agent".to_string()],
                attempts_per_task: Some(1),
                concurrency: Some(1),
                max_output_tokens: Some(2048),
                spend_limit_usd: None,
                allow_local_exec: true,
                execution_mode: Some("agentic".to_string()),
                max_turns: Some(8),
                allow_draft_experimental: false,
            },
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(detail.results.len(), 1);
        let prompts = provider.recorded_prompts();
        assert_eq!(prompts.len(), 2, "two turns expected");
        for prompt in &prompts {
            assert!(
                !prompt.contains(secret),
                "secret leaked to the provider prompt: {prompt}"
            );
        }
        // The second prompt contains the redacted tool observation.
        assert!(prompts[1].contains("[REDACTED_ACCESS_TOKEN_"));
        // The persisted tool trace is redacted as well.
        let output: Value = serde_json::from_str(&detail.results[0].verifier_output_json).unwrap();
        let trace = output["details"]["tool_trace"].as_array().unwrap();
        assert_eq!(trace[0]["action"], "read_file");
        assert!(
            !trace[0]["summary"].as_str().unwrap_or("").contains(secret),
            "secret leaked into the persisted tool trace"
        );
        assert!(trace[0]["summary"]
            .as_str()
            .unwrap_or("")
            .contains("[REDACTED_ACCESS_TOKEN_"));
        let _ = fs::remove_dir_all(&repo);
    }
}
