//! Pluggable execution backends for isolated benchmark verification:
//! local detached worktree (with non-destructive dependency env forwarding),
//! local Docker, and a remote sandbox HTTP API client.

use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use super::executor::{
    apply_patch, docker_available, run_shell_command_with_env, validate_patch_safety,
    validate_verify_cmd, WorktreeGuard,
};

pub const EXECUTION_MODE_LOCAL_WORKTREE: &str = "local_worktree_isolated";
pub const EXECUTION_MODE_DOCKER: &str = "docker_isolated";
// Remote sandbox execution is experimental: it transfers the repository via a
// git bundle and is not part of the verified local execution path.
pub const EXECUTION_MODE_REMOTE_SANDBOX: &str = "remote_sandbox_api";

static REMOTE_BUNDLE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BackendsStatus {
    pub local_worktree: bool,
    pub local_docker: bool,
    pub remote_sandbox_api: bool,
    pub docker_available: bool,
    pub sandbox_url_configured: bool,
    pub default_backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub execution_backend_env: Option<String>,
    /// Honest caveat for the experimental remote sandbox transfer path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub experimental_warning: Option<String>,
}

pub const REMOTE_SANDBOX_EXPERIMENTAL_WARNING: &str =
    "Experimental: remote sandbox git transfer is not part of the verified local execution path";

#[derive(Debug, Clone, Default)]
pub struct DependencyEnvironment {
    pub envs: Vec<(String, String)>,
    pub forwarded_envs: Vec<String>,
    pub chips: Vec<String>,
}

fn path_separator() -> char {
    if cfg!(windows) {
        ';'
    } else {
        ':'
    }
}

/// Detect local dependency caches from the original repository without copying
/// or mutating it. The returned env vars point at existing caches so detached
/// worktrees reuse installed dependencies and build artifacts.
pub fn detect_dependency_env(repo_path: &Path) -> DependencyEnvironment {
    let mut out = DependencyEnvironment::default();
    let existing_path = std::env::var("PATH").ok();
    let mut path_prefixes: Vec<PathBuf> = Vec::new();

    let dot_venv = repo_path.join(".venv");
    let plain_venv = repo_path.join("venv");
    let venv = if dot_venv.is_dir() {
        Some(dot_venv)
    } else if plain_venv.is_dir() {
        Some(plain_venv)
    } else {
        None
    };
    if let Some(venv) = venv {
        let bin = if cfg!(windows) {
            venv.join("Scripts")
        } else {
            venv.join("bin")
        };
        let venv_str = venv.to_string_lossy().to_string();
        out.envs.push(("VIRTUAL_ENV".to_string(), venv_str.clone()));
        out.envs
            .push(("UV_PROJECT_ENVIRONMENT".to_string(), venv_str));
        out.envs.push(("UV_NO_SYNC".to_string(), "1".to_string()));
        out.envs.push(("UV_OFFLINE".to_string(), "1".to_string()));
        path_prefixes.push(bin);
        out.forwarded_envs.push("VIRTUAL_ENV".to_string());
        out.forwarded_envs
            .push("UV_PROJECT_ENVIRONMENT".to_string());
        out.forwarded_envs.push("UV_NO_SYNC".to_string());
        out.forwarded_envs.push("UV_OFFLINE".to_string());
        out.forwarded_envs.push("PATH (.venv)".to_string());
        out.chips.push("Python .venv".to_string());
    }

    let target = repo_path.join("target");
    if repo_path.join("Cargo.toml").is_file() || target.is_dir() {
        out.envs.push((
            "CARGO_TARGET_DIR".to_string(),
            target.to_string_lossy().to_string(),
        ));
        out.forwarded_envs.push("CARGO_TARGET_DIR".to_string());
        out.chips.push("Rust target".to_string());
    }

    let node_modules = repo_path.join("node_modules");
    if node_modules.is_dir() {
        out.envs.push((
            "NODE_PATH".to_string(),
            node_modules.to_string_lossy().to_string(),
        ));
        path_prefixes.push(node_modules.join(".bin"));
        out.forwarded_envs.push("NODE_PATH".to_string());
        out.forwarded_envs
            .push("PATH (node_modules/.bin)".to_string());
        out.chips.push("Node modules".to_string());
    }

    if !path_prefixes.is_empty() {
        let mut path_value = path_prefixes
            .iter()
            .map(|p| p.to_string_lossy().to_string())
            .collect::<Vec<_>>()
            .join(&path_separator().to_string());
        if let Some(existing) = existing_path.filter(|s| !s.trim().is_empty()) {
            path_value.push(path_separator());
            path_value.push_str(&existing);
        }
        out.envs.push(("PATH".to_string(), path_value));
    }

    out
}

fn is_command_token_boundary(prev: Option<char>) -> bool {
    match prev {
        None => true,
        Some(ch) => {
            ch.is_whitespace() || matches!(ch, '"' | '\'' | '&' | '|' | ';' | '(' | '=' | ',')
        }
    }
}

/// Rewrite leading relative `.venv/...` (or `.venv\...`) executable paths in
/// a verify command to an absolute path rooted at the source repository's
/// dependency environment. Worktrees do not track `.venv`, so relative paths
/// fail there even though the source checkout has dependencies installed.
pub(crate) fn rewrite_relative_venv_paths_with_dir(verify_cmd: &str, venv_dir: &Path) -> String {
    let plain_venv = venv_dir
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| name.eq_ignore_ascii_case("venv"))
        .unwrap_or(false);
    let prefixes: &[&str] = if plain_venv {
        &[".venv/", ".venv\\", "venv/", "venv\\"]
    } else {
        &[".venv/", ".venv\\"]
    };
    let mut out = String::with_capacity(verify_cmd.len() + 64);
    let mut index = 0usize;
    while index < verify_cmd.len() {
        let rest = &verify_cmd[index..];
        let matched = prefixes.iter().find(|prefix| {
            rest.starts_with(**prefix)
                && is_command_token_boundary(verify_cmd[..index].chars().next_back())
        });
        if let Some(prefix) = matched {
            let after_prefix = index + prefix.len();
            let token_rest = &verify_cmd[after_prefix..];
            let rel_len = token_rest
                .find(|ch: char| {
                    ch.is_whitespace() || matches!(ch, '"' | '\'' | '&' | '|' | ';' | ')' | '(')
                })
                .unwrap_or(token_rest.len());
            let suffix = &token_rest[..rel_len];
            let mut absolute = venv_dir.to_path_buf();
            for part in suffix.split(['/', '\\']).filter(|part| !part.is_empty()) {
                absolute.push(part);
            }
            let absolute_text = absolute.to_string_lossy().to_string();
            let prev = verify_cmd[..index].chars().next_back();
            let needs_quotes = absolute_text.chars().any(char::is_whitespace)
                && !matches!(prev, Some('"') | Some('\''));
            if needs_quotes {
                out.push('"');
                out.push_str(&absolute_text);
                out.push('"');
            } else {
                out.push_str(&absolute_text);
            }
            index = after_prefix + rel_len;
            continue;
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

pub(crate) fn rewrite_relative_venv_cmd(verify_cmd: &str, repo_path: &Path) -> String {
    let dot_venv = repo_path.join(".venv");
    let plain_venv = repo_path.join("venv");
    let venv_dir = if dot_venv.is_dir() {
        dot_venv
    } else if plain_venv.is_dir() {
        plain_venv
    } else {
        dot_venv
    };
    rewrite_relative_venv_paths_with_dir(verify_cmd, &venv_dir)
}

pub fn detect_dependency_chips(repo_path: Option<&str>) -> Vec<String> {
    repo_path
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Path::new)
        .map(|p| detect_dependency_env(p).chips)
        .unwrap_or_default()
}

/// Subtle warning for verify commands with shell syntax that may behave
/// differently between POSIX shells and Windows cmd.exe.
pub fn verify_cmd_shell_warning(verify_cmd: Option<&str>) -> Option<String> {
    let cmd = verify_cmd?.trim();
    if cmd.is_empty() {
        return None;
    }
    let has_shell_syntax = cmd.contains("&&")
        || cmd.contains("||")
        || cmd.contains('|')
        || cmd.contains('>')
        || cmd.contains('<')
        || cmd.contains(';')
        || cmd.contains("$(")
        || cmd.contains("${")
        || cmd.contains(" 2>&1")
        || cmd.starts_with("cd ");
    if has_shell_syntax {
        Some(
            "verify_cmd contains shell syntax that may need editing on Windows (cmd.exe)."
                .to_string(),
        )
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub struct BackendExecuteRequest {
    pub repo_path: PathBuf,
    pub base_commit: String,
    pub test_patch: String,
    /// `None` means run only test_patch (fail-before phase).
    pub candidate_patch: Option<String>,
    pub verify_cmd: String,
    pub timeout_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct BackendExecuteResult {
    pub patch_applied: bool,
    pub apply_error: Option<String>,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub duration_ms: i64,
    pub stdout_tail: String,
    pub stderr_tail: String,
    pub execution_mode: String,
    #[serde(default)]
    pub forwarded_envs: Vec<String>,
    #[serde(default)]
    pub preview_url: Option<String>,
}

pub trait ExecutionBackend: Send + Sync {
    #[allow(dead_code)]
    fn name(&self) -> &'static str;
    fn available(&self) -> bool;
    fn execute(&self, request: &BackendExecuteRequest) -> Result<BackendExecuteResult>;
}

pub struct LocalWorktreeBackend;

impl LocalWorktreeBackend {
    fn run(&self, request: &BackendExecuteRequest) -> Result<BackendExecuteResult> {
        validate_verify_cmd(&request.verify_cmd)?;
        validate_patch_safety(&request.test_patch)?;
        if let Some(candidate) = request.candidate_patch.as_deref() {
            validate_patch_safety(candidate)?;
            if candidate.trim().is_empty() {
                return Ok(BackendExecuteResult {
                    patch_applied: false,
                    apply_error: Some("candidate patch is empty".to_string()),
                    exit_code: None,
                    timed_out: false,
                    duration_ms: 0,
                    stdout_tail: String::new(),
                    stderr_tail: String::new(),
                    execution_mode: EXECUTION_MODE_LOCAL_WORKTREE.to_string(),
                    forwarded_envs: Vec::new(),
                    preview_url: None,
                });
            }
        }
        let started = Instant::now();
        let dependency_env = detect_dependency_env(&request.repo_path);
        let verify_cmd = rewrite_relative_venv_cmd(&request.verify_cmd, &request.repo_path);
        let guard = WorktreeGuard::create(&request.repo_path, &request.base_commit)?;
        let worktree = guard.path().to_path_buf();
        if let Err(err) = apply_patch(&worktree, &request.test_patch, "test") {
            return Ok(BackendExecuteResult {
                patch_applied: false,
                apply_error: Some(err.to_string()),
                exit_code: None,
                timed_out: false,
                duration_ms: started.elapsed().as_millis() as i64,
                stdout_tail: String::new(),
                stderr_tail: String::new(),
                execution_mode: EXECUTION_MODE_LOCAL_WORKTREE.to_string(),
                forwarded_envs: dependency_env.forwarded_envs,
                preview_url: None,
            });
        }
        if let Some(candidate) = request.candidate_patch.as_deref() {
            if let Err(err) = apply_patch(&worktree, candidate, "candidate") {
                return Ok(BackendExecuteResult {
                    patch_applied: false,
                    apply_error: Some(err.to_string()),
                    exit_code: None,
                    timed_out: false,
                    duration_ms: started.elapsed().as_millis() as i64,
                    stdout_tail: String::new(),
                    stderr_tail: String::new(),
                    execution_mode: EXECUTION_MODE_LOCAL_WORKTREE.to_string(),
                    forwarded_envs: dependency_env.forwarded_envs,
                    preview_url: None,
                });
            }
        }
        let run = run_shell_command_with_env(
            &worktree,
            &verify_cmd,
            request.timeout_secs,
            false,
            &dependency_env.envs,
        )?;
        drop(guard);
        Ok(BackendExecuteResult {
            patch_applied: true,
            apply_error: None,
            exit_code: run.exit_code,
            timed_out: run.timed_out,
            duration_ms: started.elapsed().as_millis() as i64,
            stdout_tail: run.stdout,
            stderr_tail: run.stderr,
            execution_mode: run.execution_mode,
            forwarded_envs: dependency_env.forwarded_envs,
            preview_url: None,
        })
    }
}

impl ExecutionBackend for LocalWorktreeBackend {
    fn name(&self) -> &'static str {
        "local_worktree"
    }

    fn available(&self) -> bool {
        true
    }

    fn execute(&self, request: &BackendExecuteRequest) -> Result<BackendExecuteResult> {
        self.run(request)
    }
}

pub struct LocalDockerBackend;

impl ExecutionBackend for LocalDockerBackend {
    fn name(&self) -> &'static str {
        "local_docker"
    }

    fn available(&self) -> bool {
        docker_available()
    }

    fn execute(&self, request: &BackendExecuteRequest) -> Result<BackendExecuteResult> {
        validate_verify_cmd(&request.verify_cmd)?;
        validate_patch_safety(&request.test_patch)?;
        if let Some(candidate) = request.candidate_patch.as_deref() {
            validate_patch_safety(candidate)?;
            if candidate.trim().is_empty() {
                return Ok(BackendExecuteResult {
                    patch_applied: false,
                    apply_error: Some("candidate patch is empty".to_string()),
                    exit_code: None,
                    timed_out: false,
                    duration_ms: 0,
                    stdout_tail: String::new(),
                    stderr_tail: String::new(),
                    execution_mode: EXECUTION_MODE_DOCKER.to_string(),
                    forwarded_envs: Vec::new(),
                    preview_url: None,
                });
            }
        }
        let started = Instant::now();
        let guard = WorktreeGuard::create(&request.repo_path, &request.base_commit)?;
        let worktree = guard.path().to_path_buf();
        if let Err(err) = apply_patch(&worktree, &request.test_patch, "test") {
            return Ok(BackendExecuteResult {
                patch_applied: false,
                apply_error: Some(err.to_string()),
                exit_code: None,
                timed_out: false,
                duration_ms: started.elapsed().as_millis() as i64,
                stdout_tail: String::new(),
                stderr_tail: String::new(),
                execution_mode: EXECUTION_MODE_DOCKER.to_string(),
                forwarded_envs: Vec::new(),
                preview_url: None,
            });
        }
        if let Some(candidate) = request.candidate_patch.as_deref() {
            if let Err(err) = apply_patch(&worktree, candidate, "candidate") {
                return Ok(BackendExecuteResult {
                    patch_applied: false,
                    apply_error: Some(err.to_string()),
                    exit_code: None,
                    timed_out: false,
                    duration_ms: started.elapsed().as_millis() as i64,
                    stdout_tail: String::new(),
                    stderr_tail: String::new(),
                    execution_mode: EXECUTION_MODE_DOCKER.to_string(),
                    forwarded_envs: Vec::new(),
                    preview_url: None,
                });
            }
        }
        let run = run_shell_command_with_env(
            &worktree,
            &request.verify_cmd,
            request.timeout_secs,
            true,
            &[],
        )?;
        drop(guard);
        Ok(BackendExecuteResult {
            patch_applied: true,
            apply_error: None,
            exit_code: run.exit_code,
            timed_out: run.timed_out,
            duration_ms: started.elapsed().as_millis() as i64,
            stdout_tail: run.stdout,
            stderr_tail: run.stderr,
            execution_mode: run.execution_mode,
            forwarded_envs: Vec::new(),
            preview_url: None,
        })
    }
}

pub fn sandbox_url() -> Option<String> {
    std::env::var("PALINEX_SANDBOX_URL")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
}

pub fn sandbox_token() -> Option<String> {
    std::env::var("PALINEX_SANDBOX_TOKEN")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn remote_sandbox_configured() -> bool {
    sandbox_url().is_some()
}

pub struct RemoteSandboxApiBackend {
    pub url: String,
    pub token: Option<String>,
    pub image: String,
}

impl RemoteSandboxApiBackend {
    pub fn from_env() -> Self {
        let image = std::env::var("PALINEX_SANDBOX_IMAGE")
            .ok()
            .or_else(|| std::env::var("PALINEX_DOCKER_IMAGE").ok())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "python:3.12-slim".to_string());
        Self {
            url: sandbox_url().unwrap_or_default(),
            token: sandbox_token(),
            image,
        }
    }
}

fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3F) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((triple >> 6) & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(triple & 0x3F) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

fn create_repo_bundle(repo_path: &Path, base_commit: &str) -> Result<PathBuf> {
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let counter = REMOTE_BUNDLE_COUNTER.fetch_add(1, Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!(
        "palinex-sandbox-bundle-{}-{}-{}.bundle",
        std::process::id(),
        counter,
        nonce
    ));
    let path_str = path.to_string_lossy().to_string();
    // Minimal single-commit bundle: only the base commit (and its objects) is
    // transferred. Unrelated branches and full repository history are never
    // sent to a remote sandbox (in particular, `--all` is never used).
    // `git bundle create` refuses raw-SHA revspecs ("Refusing to create an
    // empty bundle"), so a unique temporary ref pointing at base_commit is
    // created and deleted around the call. The ref name is unique per call so
    // concurrent bundles never collide.
    let temp_ref = format!(
        "refs/palinex/bundle/{}/{counter}/{nonce}",
        std::process::id()
    );
    let git_cmd = |args: Vec<&str>| {
        let mut cmd = crate::process::command("git");
        cmd.arg("-C")
            .arg(repo_path)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .args(args);
        cmd
    };
    let create_ref_output = git_cmd(vec!["update-ref", &temp_ref, base_commit])
        .output()
        .context("failed to run git update-ref")?;
    if !create_ref_output.status.success() {
        return Err(anyhow!(
            "git update-ref {} {} failed: {}",
            temp_ref,
            base_commit,
            String::from_utf8_lossy(&create_ref_output.stderr)
                .trim()
                .chars()
                .take(400)
                .collect::<String>()
        ));
    }
    let has_parent = crate::process::command("git")
        .arg("-C")
        .arg(repo_path)
        .args([
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("{base_commit}^"),
        ])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false);
    // `temp_ref --not <base_commit>^` is the single-commit range
    // `<base_commit>^..<base_commit>`; for a root commit there is no parent,
    // so the ref alone is used.
    let parent_rev = format!("{base_commit}^");
    let mut args: Vec<&str> = vec!["bundle", "create", "--quiet", &path_str, &temp_ref];
    if has_parent {
        args.push("--not");
        args.push(&parent_rev);
    }
    let output = git_cmd(args)
        .output()
        .context("failed to run git bundle create")?;
    // Best-effort cleanup of the temporary ref on every path.
    let _ = git_cmd(vec!["update-ref", "-d", &temp_ref]).output();
    if !output.status.success() {
        let _ = std::fs::remove_file(&path);
        return Err(anyhow!(
            "git bundle create failed for single-commit bundle at {base_commit}: {}",
            String::from_utf8_lossy(&output.stderr)
                .trim()
                .chars()
                .take(400)
                .collect::<String>()
        ));
    }
    Ok(path)
}

fn http_json_request(
    method: &str,
    url: &str,
    token: Option<&str>,
    body: Option<Value>,
    timeout_secs: u64,
) -> Result<(u16, Value)> {
    let method = method.to_string();
    let url = url.to_string();
    let token = token.map(str::to_string);
    let body_text = body.map(|v| v.to_string());
    let timeout = Duration::from_secs(timeout_secs.clamp(5, 300));
    let join = std::thread::spawn(move || -> Result<(u16, Value)> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("failed to build sandbox HTTP runtime")?;
        runtime.block_on(async move {
            let client = reqwest::Client::builder()
                .timeout(timeout)
                .build()
                .context("failed to build sandbox HTTP client")?;
            let mut request = match method.as_str() {
                "GET" => client.get(&url),
                "POST" => client.post(&url),
                "DELETE" => client.delete(&url),
                other => return Err(anyhow!("unsupported sandbox HTTP method {other}")),
            };
            if let Some(token) = token {
                request = request
                    .header("Authorization", format!("Bearer {token}"))
                    .header("x-api-key", token);
            }
            if let Some(body) = body_text {
                request = request
                    .header("Content-Type", "application/json")
                    .body(body);
            }
            let response = request
                .send()
                .await
                .context("sandbox HTTP request failed")?;
            let status = response.status().as_u16();
            let text = response.text().await.unwrap_or_default();
            let value = if text.trim().is_empty() {
                Value::Null
            } else {
                serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text))
            };
            Ok((status, value))
        })
    });
    join.join()
        .map_err(|_| anyhow!("sandbox HTTP worker thread panicked"))?
}

fn sandbox_error_message(value: &Value) -> String {
    value
        .get("error")
        .and_then(|v| v.as_str())
        .or_else(|| value.get("message").and_then(|v| v.as_str()))
        .unwrap_or("unknown sandbox error")
        .chars()
        .take(300)
        .collect()
}

impl ExecutionBackend for RemoteSandboxApiBackend {
    fn name(&self) -> &'static str {
        "remote_sandbox_api"
    }

    fn available(&self) -> bool {
        !self.url.trim().is_empty()
    }

    fn execute(&self, request: &BackendExecuteRequest) -> Result<BackendExecuteResult> {
        validate_verify_cmd(&request.verify_cmd)?;
        validate_patch_safety(&request.test_patch)?;
        if let Some(candidate) = request.candidate_patch.as_deref() {
            validate_patch_safety(candidate)?;
            if candidate.trim().is_empty() {
                return Ok(BackendExecuteResult {
                    patch_applied: false,
                    apply_error: Some("candidate patch is empty".to_string()),
                    exit_code: None,
                    timed_out: false,
                    duration_ms: 0,
                    stdout_tail: String::new(),
                    stderr_tail: String::new(),
                    execution_mode: EXECUTION_MODE_REMOTE_SANDBOX.to_string(),
                    forwarded_envs: vec!["remote_sandbox_api".to_string()],
                    preview_url: None,
                });
            }
        }
        if !self.available() {
            return Err(anyhow!(
                "remote sandbox API is not configured (set PALINEX_SANDBOX_URL)"
            ));
        }
        let started = Instant::now();
        let bundle_path = create_repo_bundle(&request.repo_path, &request.base_commit)?;
        let bundle_bytes = std::fs::read(&bundle_path).with_context(|| {
            format!(
                "failed to read git bundle {}",
                bundle_path.to_string_lossy()
            )
        });
        let _ = std::fs::remove_file(&bundle_path);
        let bundle_b64 = base64_encode(&bundle_bytes?);
        let base_url = self.url.trim_end_matches('/');
        let create_body = json!({
            "base_commit": request.base_commit,
            "repo_bundle_b64": bundle_b64,
            "image": self.image,
            "verify_cmd": request.verify_cmd,
        });
        let (status, created) = http_json_request(
            "POST",
            &format!("{base_url}/v1/sandboxes"),
            self.token.as_deref(),
            Some(create_body),
            request.timeout_secs + 15,
        )?;
        if !(200..300).contains(&status) {
            return Err(anyhow!(
                "sandbox create failed (HTTP {status}): {}",
                sandbox_error_message(&created)
            ));
        }
        let sandbox_id = created
            .get("sandbox_id")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| anyhow!("sandbox create response missing sandbox_id"))?;
        let mut preview_url = created
            .get("preview_url")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        let token = self.token.as_deref();

        let outcome = (|| -> Result<BackendExecuteResult> {
            let apply_remote = |patch: &str, label: &str| -> Result<Option<String>> {
                let (status, response) = http_json_request(
                    "POST",
                    &format!("{base_url}/v1/sandboxes/{sandbox_id}/apply-patch"),
                    token,
                    Some(json!({"patch": patch, "label": label})),
                    request.timeout_secs + 10,
                )?;
                if !(200..300).contains(&status) {
                    return Err(anyhow!(
                        "sandbox apply-patch ({label}) failed (HTTP {status}): {}",
                        sandbox_error_message(&response)
                    ));
                }
                let applied = response
                    .get("applied")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if applied {
                    Ok(None)
                } else {
                    Ok(Some(
                        response
                            .get("error")
                            .and_then(|v| v.as_str())
                            .unwrap_or("patch was not applied")
                            .to_string(),
                    ))
                }
            };

            if !request.test_patch.trim().is_empty() {
                if let Some(error) = apply_remote(&request.test_patch, "test")? {
                    return Ok(BackendExecuteResult {
                        patch_applied: false,
                        apply_error: Some(format!("test_patch apply failed: {error}")),
                        exit_code: None,
                        timed_out: false,
                        duration_ms: started.elapsed().as_millis() as i64,
                        stdout_tail: String::new(),
                        stderr_tail: String::new(),
                        execution_mode: EXECUTION_MODE_REMOTE_SANDBOX.to_string(),
                        forwarded_envs: vec!["remote_sandbox_api".to_string()],
                        preview_url: preview_url.clone(),
                    });
                }
            }
            if let Some(candidate) = request.candidate_patch.as_deref() {
                if let Some(error) = apply_remote(candidate, "candidate")? {
                    return Ok(BackendExecuteResult {
                        patch_applied: false,
                        apply_error: Some(error),
                        exit_code: None,
                        timed_out: false,
                        duration_ms: started.elapsed().as_millis() as i64,
                        stdout_tail: String::new(),
                        stderr_tail: String::new(),
                        execution_mode: EXECUTION_MODE_REMOTE_SANDBOX.to_string(),
                        forwarded_envs: vec!["remote_sandbox_api".to_string()],
                        preview_url: preview_url.clone(),
                    });
                }
            }
            let (status, exec) = http_json_request(
                "POST",
                &format!("{base_url}/v1/sandboxes/{sandbox_id}/exec"),
                token,
                Some(json!({
                    "cmd": request.verify_cmd,
                    "timeout_secs": request.timeout_secs,
                })),
                request.timeout_secs + 20,
            )?;
            if !(200..300).contains(&status) {
                return Err(anyhow!(
                    "sandbox exec failed (HTTP {status}): {}",
                    sandbox_error_message(&exec)
                ));
            }
            if let Some(url) = exec.get("preview_url").and_then(|v| v.as_str()) {
                preview_url = Some(url.to_string());
            }
            Ok(BackendExecuteResult {
                patch_applied: true,
                apply_error: None,
                exit_code: exec
                    .get("exit_code")
                    .and_then(|v| v.as_i64())
                    .map(|v| v as i32),
                timed_out: exec
                    .get("timed_out")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false),
                duration_ms: exec
                    .get("duration_ms")
                    .and_then(|v| v.as_i64())
                    .unwrap_or_else(|| started.elapsed().as_millis() as i64),
                stdout_tail: exec
                    .get("stdout_tail")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                stderr_tail: exec
                    .get("stderr_tail")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                execution_mode: EXECUTION_MODE_REMOTE_SANDBOX.to_string(),
                forwarded_envs: vec!["remote_sandbox_api".to_string()],
                preview_url: preview_url.clone(),
            })
        })();

        // Best-effort cleanup on every completion or error path.
        let _ = http_json_request(
            "DELETE",
            &format!("{base_url}/v1/sandboxes/{sandbox_id}"),
            token,
            None,
            15,
        );
        outcome
    }
}

pub fn backends_status() -> BackendsStatus {
    let docker = docker_available();
    let sandbox_url_configured = remote_sandbox_configured();
    let requested = requested_backend_env();
    // Report the requested backend honestly even when it is unavailable; a
    // requested-but-missing backend is an error at execution time, never a
    // silent downgrade to the local worktree.
    let default_backend = match requested.as_deref() {
        Some("docker" | "docker_isolated" | "local_docker") => EXECUTION_MODE_DOCKER.to_string(),
        Some("remote" | "remote_sandbox" | "remote_sandbox_api") => {
            EXECUTION_MODE_REMOTE_SANDBOX.to_string()
        }
        _ => EXECUTION_MODE_LOCAL_WORKTREE.to_string(),
    };
    BackendsStatus {
        local_worktree: true,
        local_docker: docker,
        remote_sandbox_api: sandbox_url_configured,
        docker_available: docker,
        sandbox_url_configured,
        default_backend,
        execution_backend_env: requested,
        experimental_warning: Some(REMOTE_SANDBOX_EXPERIMENTAL_WARNING.to_string()),
    }
}

fn requested_backend_env() -> Option<String> {
    std::env::var("PALINEX_EXECUTION_BACKEND")
        .ok()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
}

/// Resolve an explicitly requested execution backend. If the requested
/// backend (`docker`/`docker_isolated`/`local_docker` or
/// `remote`/`remote_sandbox_api`) is unavailable, this returns an error and
/// never silently falls back to `local_worktree_isolated`.
/// `None` selects the default local mode (explicitly consented by callers).
pub fn resolve_backend(requested: Option<&str>) -> Result<Box<dyn ExecutionBackend>> {
    resolve_backend_with_availability(requested, docker_available(), remote_sandbox_configured())
}

/// Availability-injectable core of [`resolve_backend`] so tests can verify
/// refusal behavior without a Docker daemon or sandbox URL.
pub fn resolve_backend_with_availability(
    requested: Option<&str>,
    docker_up: bool,
    sandbox_configured: bool,
) -> Result<Box<dyn ExecutionBackend>> {
    let Some(raw) = requested.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(Box::new(LocalWorktreeBackend));
    };
    let normalized = raw.to_ascii_lowercase();
    match normalized.as_str() {
        "local" | "local_worktree" | "local_worktree_isolated" => {
            Ok(Box::new(LocalWorktreeBackend))
        }
        "docker" | "docker_isolated" | "local_docker" => {
            if docker_up {
                Ok(Box::new(LocalDockerBackend))
            } else {
                Err(anyhow!(
                    "requested execution backend '{normalized}' (docker_isolated) is unavailable: \
                     the Docker daemon is not reachable; refusing to silently downgrade to \
                     local_worktree_isolated. Start Docker or explicitly request \
                     local_worktree_isolated."
                ))
            }
        }
        "remote" | "remote_sandbox" | "remote_sandbox_api" => {
            if sandbox_configured {
                Ok(Box::new(RemoteSandboxApiBackend::from_env()))
            } else {
                Err(anyhow!(
                    "requested execution backend '{normalized}' (remote_sandbox_api) is \
                     unavailable: PALINEX_SANDBOX_URL is not configured; refusing to silently \
                     downgrade to local_worktree_isolated. Configure the sandbox API or \
                     explicitly request local_worktree_isolated."
                ))
            }
        }
        other => Err(anyhow!(
            "unknown execution backend '{other}'; expected local_worktree_isolated, \
             docker_isolated or remote_sandbox_api"
        )),
    }
}

/// Select the backend for a caller that may explicitly prefer Docker.
/// Honors an explicit `PALINEX_EXECUTION_BACKEND` request first. Any
/// explicitly requested (or preferred) sandboxed backend that is unavailable
/// is a hard error: local worktree execution is used only when explicitly
/// requested or when the default local mode is selected without a Docker
/// preference.
pub fn select_backend(prefer_docker: bool) -> Result<Box<dyn ExecutionBackend>> {
    if let Some(requested) = requested_backend_env() {
        return resolve_backend(Some(&requested));
    }
    if prefer_docker {
        if docker_available() {
            return Ok(Box::new(LocalDockerBackend));
        }
        return Err(anyhow!(
            "docker_isolated execution was requested (prefer_docker) but the Docker daemon \
             is not reachable; refusing to silently downgrade to local_worktree_isolated. \
             Start Docker or explicitly request local_worktree_isolated."
        ));
    }
    Ok(Box::new(LocalWorktreeBackend))
}

/// Backend stub for an explicitly requested backend that is unavailable.
/// Executing on it always fails loudly; it never runs untrusted code on the
/// host and never silently downgrades to the local worktree.
struct UnavailableBackend {
    requested: String,
    message: String,
}

impl ExecutionBackend for UnavailableBackend {
    fn name(&self) -> &'static str {
        "unavailable"
    }

    fn available(&self) -> bool {
        false
    }

    fn execute(&self, _request: &BackendExecuteRequest) -> Result<BackendExecuteResult> {
        Err(anyhow!(
            "requested execution backend '{}' is unavailable; refusing to silently downgrade \
             to local_worktree_isolated: {}",
            self.requested,
            self.message
        ))
    }
}

pub fn default_backend(prefer_docker: bool) -> Box<dyn ExecutionBackend> {
    match select_backend(prefer_docker) {
        Ok(backend) => backend,
        Err(err) => {
            let requested =
                requested_backend_env().unwrap_or_else(|| "docker_isolated".to_string());
            Box::new(UnavailableBackend {
                requested,
                message: err.to_string(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::fs;
    use std::io::{Read, Write};
    use std::net::{SocketAddr, TcpListener};
    use std::process::Command;
    use std::sync::Arc;
    use std::thread::JoinHandle;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[derive(Debug, Clone)]
    struct RecordedRequest {
        method: String,
        path: String,
        headers: BTreeMap<String, String>,
        body: String,
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> Option<RecordedRequest> {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 4096];
        let header_end;
        loop {
            let n = stream.read(&mut chunk).ok()?;
            if n == 0 {
                return None;
            }
            buf.extend_from_slice(&chunk[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                header_end = pos + 4;
                break;
            }
            if buf.len() > 2_000_000 {
                return None;
            }
        }
        let header_text = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let mut lines = header_text.lines();
        let request_line = lines.next()?;
        let mut parts = request_line.split_whitespace();
        let method = parts.next()?.to_string();
        let path = parts.next()?.to_string();
        let mut headers = BTreeMap::new();
        for line in lines {
            if let Some((k, v)) = line.split_once(':') {
                headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
            }
        }
        let content_length = headers
            .get("content-length")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(0);
        let mut body_bytes = buf[header_end..].to_vec();
        while body_bytes.len() < content_length {
            let n = stream.read(&mut chunk).ok()?;
            if n == 0 {
                break;
            }
            body_bytes.extend_from_slice(&chunk[..n]);
        }
        body_bytes.truncate(content_length);
        Some(RecordedRequest {
            method,
            path,
            headers,
            body: String::from_utf8_lossy(&body_bytes).to_string(),
        })
    }

    fn start_mock_server(
        responses: Vec<(u16, Value)>,
    ) -> (
        String,
        Arc<std::sync::Mutex<Vec<RecordedRequest>>>,
        JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        let recorded = Arc::new(std::sync::Mutex::new(Vec::new()));
        let recorded_clone = recorded.clone();
        let max_requests = responses.len();
        let handle = std::thread::spawn(move || {
            for idx in 0..max_requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let Some(request) = read_http_request(&mut stream) else {
                    break;
                };
                recorded_clone.lock().unwrap().push(request);
                let (status, body) = responses.get(idx).cloned().unwrap_or((200, Value::Null));
                let reason = if status >= 400 {
                    "Internal Server Error"
                } else {
                    "OK"
                };
                let body_text = body.to_string();
                let response = format!(
                    "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body_text.len(),
                    body_text
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://{addr}"), recorded, handle)
    }

    fn temp_git_repo() -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "palinex_backend_test_{}_{}",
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
            assert!(out.status.success(), "git {:?} failed", args);
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "fixture@example.test"]);
        git(&["config", "user.name", "Fixture"]);
        fs::write(dir.join("a.txt"), "one\n").unwrap();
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

    #[test]
    fn dependency_env_detection_forwards_paths_without_mutating_repo() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "palinex_dep_env_test_{}_{}",
            std::process::id(),
            nonce
        ));
        let venv_bin = if cfg!(windows) {
            dir.join(".venv").join("Scripts")
        } else {
            dir.join(".venv").join("bin")
        };
        fs::create_dir_all(&venv_bin).unwrap();
        fs::create_dir_all(dir.join("node_modules").join(".bin")).unwrap();
        fs::write(dir.join("Cargo.toml"), "[package]\nname=\"x\"\n").unwrap();
        let before: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        let dep = detect_dependency_env(&dir);
        let map: BTreeMap<String, String> = dep.envs.iter().cloned().collect();
        let venv_abs = dir.join(".venv").to_string_lossy().to_string();
        assert_eq!(map.get("VIRTUAL_ENV"), Some(&venv_abs));
        assert_eq!(map.get("UV_PROJECT_ENVIRONMENT"), Some(&venv_abs));
        assert_eq!(map.get("UV_NO_SYNC").map(String::as_str), Some("1"));
        assert_eq!(map.get("UV_OFFLINE").map(String::as_str), Some("1"));
        assert!(map.contains_key("CARGO_TARGET_DIR"));
        assert!(map.contains_key("NODE_PATH"));
        let path_value = map.get("PATH").cloned().unwrap_or_default();
        assert!(path_value.contains(".venv"));
        assert!(path_value.contains("node_modules"));
        assert!(dep.forwarded_envs.iter().any(|e| e == "VIRTUAL_ENV"));
        assert!(dep
            .forwarded_envs
            .iter()
            .any(|e| e == "UV_PROJECT_ENVIRONMENT"));
        assert!(dep.forwarded_envs.iter().any(|e| e == "UV_NO_SYNC"));
        assert!(dep.forwarded_envs.iter().any(|e| e == "UV_OFFLINE"));
        assert!(dep.forwarded_envs.iter().any(|e| e == "CARGO_TARGET_DIR"));
        assert!(dep.forwarded_envs.iter().any(|e| e == "NODE_PATH"));
        assert!(dep.chips.iter().any(|c| c == "Python .venv"));
        assert!(dep.chips.iter().any(|c| c == "Rust target"));
        assert!(dep.chips.iter().any(|c| c == "Node modules"));
        let after: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(before, after);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn relative_venv_paths_are_rewritten_to_source_repo_and_cargo_target_reused() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "palinex_venv_rewrite_test_{}_{}",
            std::process::id(),
            nonce
        ));
        let venv = dir.join(".venv");
        let bin = if cfg!(windows) {
            venv.join("Scripts")
        } else {
            venv.join("bin")
        };
        fs::create_dir_all(&bin).unwrap();
        fs::create_dir_all(dir.join("target")).unwrap();
        let abs_python = venv
            .join("Scripts")
            .join("python.exe")
            .to_string_lossy()
            .to_string();
        for command in [
            ".venv/Scripts/python.exe -m pytest -q",
            ".venv\\Scripts\\python.exe -m pytest -q",
            ".venv/bin/python -m pytest -q",
            ".venv/Scripts/pytest.exe -q",
        ] {
            let rewritten = rewrite_relative_venv_cmd(command, &dir);
            assert!(
                !rewritten.starts_with(".venv") && !rewritten.starts_with('"'),
                "relative venv path was not rewritten: {rewritten}"
            );
            assert!(
                rewritten.contains(&venv.to_string_lossy().to_string()),
                "rewritten command does not point at source venv: {rewritten}"
            );
        }
        let exact = rewrite_relative_venv_cmd(".venv/Scripts/python.exe -m pytest", &dir);
        assert!(exact.starts_with(&abs_python), "{exact}");
        let absolute = format!("{abs_python} -m pytest");
        assert_eq!(rewrite_relative_venv_cmd(&absolute, &dir), absolute);

        let dep = detect_dependency_env(&dir);
        let map: BTreeMap<String, String> = dep.envs.iter().cloned().collect();
        let expected_target = dir.join("target").to_string_lossy().to_string();
        assert_eq!(
            map.get("CARGO_TARGET_DIR").map(String::as_str),
            Some(expected_target.as_str())
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remote_sandbox_backend_creates_applies_execs_preview_and_deletes() {
        let repo = temp_git_repo();
        let base_commit = String::from_utf8_lossy(
            &Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .trim()
        .to_string();
        let responses = vec![
            (
                200,
                json!({"sandbox_id": "sbx-1", "preview_url": "http://127.0.0.1:9999/preview"}),
            ),
            (200, json!({"applied": true})),
            (
                200,
                json!({
                    "exit_code": 0,
                    "timed_out": false,
                    "duration_ms": 42,
                    "stdout_tail": "ok",
                    "stderr_tail": "",
                    "preview_url": "http://127.0.0.1:9999/live"
                }),
            ),
            (200, json!({"deleted": true})),
        ];
        let (url, recorded, handle) = start_mock_server(responses);
        let backend = RemoteSandboxApiBackend {
            url,
            token: Some("sandbox-token".to_string()),
            image: "python:3.12-slim".to_string(),
        };
        let patch =
            "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-one\n+two\n";
        let request = BackendExecuteRequest {
            repo_path: repo.clone(),
            base_commit: base_commit.clone(),
            test_patch: String::new(),
            candidate_patch: Some(patch.to_string()),
            verify_cmd: "python -m unittest".to_string(),
            timeout_secs: 10,
        };
        let result = backend.execute(&request).unwrap();
        assert!(result.patch_applied);
        assert_eq!(result.exit_code, Some(0));
        assert_eq!(result.execution_mode, EXECUTION_MODE_REMOTE_SANDBOX);
        assert_eq!(
            result.preview_url.as_deref(),
            Some("http://127.0.0.1:9999/live")
        );
        handle.join().unwrap();
        let reqs = recorded.lock().unwrap().clone();
        assert_eq!(reqs.len(), 4);
        assert_eq!(reqs[0].method, "POST");
        assert_eq!(reqs[0].path, "/v1/sandboxes");
        let create_body: Value = serde_json::from_str(&reqs[0].body).unwrap();
        assert_eq!(
            create_body["base_commit"].as_str(),
            Some(base_commit.as_str())
        );
        assert_eq!(create_body["image"].as_str(), Some("python:3.12-slim"));
        assert_eq!(
            create_body["verify_cmd"].as_str(),
            Some("python -m unittest")
        );
        assert!(!create_body["repo_bundle_b64"]
            .as_str()
            .unwrap_or("")
            .is_empty());
        assert_eq!(
            reqs[0].headers.get("authorization").map(String::as_str),
            Some("Bearer sandbox-token")
        );
        assert_eq!(reqs[1].path, "/v1/sandboxes/sbx-1/apply-patch");
        let apply_body: Value = serde_json::from_str(&reqs[1].body).unwrap();
        assert_eq!(apply_body["label"].as_str(), Some("candidate"));
        assert_eq!(reqs[2].path, "/v1/sandboxes/sbx-1/exec");
        let exec_body: Value = serde_json::from_str(&reqs[2].body).unwrap();
        assert_eq!(exec_body["cmd"].as_str(), Some("python -m unittest"));
        assert_eq!(reqs[3].method, "DELETE");
        assert_eq!(reqs[3].path, "/v1/sandboxes/sbx-1");
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn remote_sandbox_backend_cleans_up_on_error() {
        let repo = temp_git_repo();
        let base_commit = String::from_utf8_lossy(
            &Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .trim()
        .to_string();
        let responses = vec![
            (200, json!({"sandbox_id": "sbx-err"})),
            (500, json!({"error": "apply failed"})),
            (200, json!({"deleted": true})),
        ];
        let (url, recorded, handle) = start_mock_server(responses);
        let backend = RemoteSandboxApiBackend {
            url,
            token: None,
            image: "python:3.12-slim".to_string(),
        };
        let patch =
            "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-one\n+two\n";
        let request = BackendExecuteRequest {
            repo_path: repo.clone(),
            base_commit,
            test_patch: String::new(),
            candidate_patch: Some(patch.to_string()),
            verify_cmd: "python -m unittest".to_string(),
            timeout_secs: 10,
        };
        let err = backend.execute(&request).unwrap_err();
        assert!(err.to_string().contains("apply-patch"));
        handle.join().unwrap();
        let reqs = recorded.lock().unwrap().clone();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs[2].method, "DELETE");
        assert_eq!(reqs[2].path, "/v1/sandboxes/sbx-err");
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn requested_sandbox_backends_fail_cleanly_instead_of_downgrading() {
        for name in ["docker", "docker_isolated", "local_docker"] {
            let err = match resolve_backend_with_availability(Some(name), false, false) {
                Ok(_) => panic!("requested backend '{name}' must not silently downgrade"),
                Err(err) => err,
            };
            let msg = err.to_string();
            assert!(msg.contains("refusing to silently downgrade"), "{msg}");
            assert!(msg.contains("docker_isolated"), "{msg}");
        }
        for name in ["remote", "remote_sandbox_api"] {
            let err = match resolve_backend_with_availability(Some(name), true, false) {
                Ok(_) => panic!("requested backend '{name}' must not silently downgrade"),
                Err(err) => err,
            };
            let msg = err.to_string();
            assert!(msg.contains("refusing to silently downgrade"), "{msg}");
            assert!(msg.contains("remote_sandbox_api"), "{msg}");
        }
        // Explicit local requests and the default local mode still work.
        assert_eq!(
            resolve_backend_with_availability(Some("local_worktree_isolated"), false, false)
                .unwrap()
                .name(),
            "local_worktree"
        );
        assert_eq!(
            resolve_backend_with_availability(None, false, false)
                .unwrap()
                .name(),
            "local_worktree"
        );
        assert_eq!(
            resolve_backend_with_availability(Some("docker_isolated"), true, false)
                .unwrap()
                .name(),
            "local_docker"
        );
        assert_eq!(
            resolve_backend_with_availability(Some("remote_sandbox_api"), false, true)
                .unwrap()
                .name(),
            "remote_sandbox_api"
        );
        assert!(resolve_backend_with_availability(Some("bogus"), false, false).is_err());
    }

    fn git_stdout(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    }

    fn git_ok(dir: &Path, args: &[&str]) {
        let _ = git_stdout(dir, args);
    }

    #[test]
    fn repo_bundle_is_minimal_single_commit_and_never_uses_all() {
        let repo = temp_git_repo();
        // Second commit on the default branch so the base commit has a parent.
        fs::write(repo.join("a.txt"), "two\n").unwrap();
        git_ok(&repo, &["commit", "-q", "-am", "second"]);
        let base = git_stdout(&repo, &["rev-parse", "HEAD"]).trim().to_string();
        // Unrelated branch with its own commit that must never be transferred.
        git_ok(&repo, &["checkout", "-q", "-b", "unrelated"]);
        fs::write(repo.join("unrelated.txt"), "secret-branch\n").unwrap();
        git_ok(&repo, &["add", "-A"]);
        git_ok(&repo, &["commit", "-q", "-m", "unrelated"]);
        let unrelated_tip = git_stdout(&repo, &["rev-parse", "HEAD"]).trim().to_string();
        git_ok(&repo, &["checkout", "-q", "-"]);

        let bundle = create_repo_bundle(&repo, &base).unwrap();
        let bundle_str = bundle.to_str().unwrap();
        let heads = git_stdout(&repo, &["bundle", "list-heads", bundle_str]);
        assert!(
            !heads.contains("refs/heads/"),
            "bundle must not include branch refs: {heads}"
        );
        assert!(
            !heads.contains("unrelated"),
            "bundle leaked unrelated branch: {heads}"
        );
        let head_lines: Vec<&str> = heads.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(
            head_lines.len(),
            1,
            "expected a single-commit bundle head: {heads}"
        );
        assert!(!head_lines[0].contains(&unrelated_tip));
        assert!(
            head_lines[0].starts_with(base.as_str()),
            "bundle head must point at base_commit: {heads}"
        );
        // The temporary ref used to satisfy git bundle must be cleaned up.
        let leftover = git_stdout(&repo, &["for-each-ref", "refs/palinex"]);
        assert!(
            leftover.trim().is_empty(),
            "temporary bundle ref leaked: {leftover}"
        );

        // For contrast, a `--all` bundle would include the unrelated branch.
        let all_bundle = std::env::temp_dir().join(format!(
            "palinex-all-check-{}-{}.bundle",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let all_str = all_bundle.to_str().unwrap();
        git_ok(&repo, &["bundle", "create", "--quiet", all_str, "--all"]);
        let all_heads = git_stdout(&repo, &["bundle", "list-heads", all_str]);
        assert!(all_heads.contains("refs/heads/unrelated"));

        let _ = fs::remove_file(&all_bundle);
        let _ = fs::remove_file(&bundle);
        let _ = fs::remove_dir_all(&repo);
    }

    #[test]
    fn repo_bundle_handles_root_commit_without_parent() {
        let repo = temp_git_repo();
        let root = git_stdout(&repo, &["rev-parse", "HEAD"]).trim().to_string();
        let bundle = create_repo_bundle(&repo, &root).unwrap();
        let heads = git_stdout(&repo, &["bundle", "list-heads", bundle.to_str().unwrap()]);
        let head_lines: Vec<&str> = heads.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(
            head_lines.len(),
            1,
            "root commit bundle should have one head: {heads}"
        );
        assert!(head_lines[0].starts_with(root.as_str()));
        let _ = fs::remove_file(&bundle);
        let _ = fs::remove_dir_all(&repo);
    }
}
