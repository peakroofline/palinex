//! Deterministic git episode mining and isolated worktree execution for
//! Environment Lab and executable benchmark verification.

use anyhow::{anyhow, Context, Result};
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use super::backend::{default_backend, BackendExecuteRequest, BackendExecuteResult};
use super::discovery::get_environment;
use super::reconstruct::refresh_checklist;
use super::{now_rfc3339, EnvironmentRecord};

pub const EXECUTION_MODE_DOCKER: &str = "docker_isolated";
pub const EXECUTION_MODE_LOCAL_WORKTREE: &str = "local_worktree_isolated";
const MAX_DIFF_BYTES: usize = 256 * 1024;
const MAX_CONTEXT_FILES: usize = 6;
const MAX_CONTEXT_CHARS_PER_FILE: usize = 4_000;
const MAX_CONTEXT_TOTAL_CHARS: usize = 16_000;
const MAX_OUTPUT_BYTES: usize = 32 * 1024;
const DEFAULT_TIMEOUT_SECS: u64 = 60;

static WORKTREE_COUNTER: AtomicU64 = AtomicU64::new(0);
// Git keeps all worktree metadata in the shared repository. Adding, removing and
// pruning worktrees at the same time can delete another run's metadata while it
// is still being created, so serialize those metadata commands while tests keep
// running in parallel.
static WORKTREE_GIT_LOCK: Mutex<()> = Mutex::new(());

fn git_command(repo: &Path, args: &[&str]) -> Command {
    let mut cmd = crate::process::command("git");
    cmd.arg("-C").arg(repo).args(args);
    cmd.env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0");
    cmd
}

fn run_git(repo: &Path, args: &[&str]) -> Result<std::process::Output> {
    let output = git_command(repo, args)
        .output()
        .with_context(|| format!("failed to run git {:?}", args))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(anyhow!(
            "git {:?} failed: {}",
            args,
            stderr.trim().chars().take(400).collect::<String>()
        ));
    }
    Ok(output)
}

fn git_text(repo: &Path, args: &[&str]) -> Result<String> {
    let output = run_git(repo, args)?;
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn looks_like_sha(value: &str) -> bool {
    let len = value.len();
    (len == 40 || len == 64) && value.chars().all(|c| c.is_ascii_hexdigit())
}

fn ensure_git_repo(repo_path: &Path) -> Result<()> {
    if !repo_path.exists() {
        return Err(anyhow!(
            "repository checkout does not exist on disk; restore the repository or update the environment path"
        ));
    }
    let out = git_command(repo_path, &["rev-parse", "--is-inside-work-tree"])
        .output()
        .context("failed to run git rev-parse")?;
    if !out.status.success() || String::from_utf8_lossy(&out.stdout).trim() != "true" {
        return Err(anyhow!(
            "repository path is not a local git work tree; point the environment at a git checkout"
        ));
    }
    Ok(())
}

fn spec_string(record: &EnvironmentRecord, key: &str) -> Option<String> {
    record
        .spec
        .as_ref()
        .and_then(|v| v.get(key))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn parse_timestamp(raw: &str) -> Option<DateTime<Utc>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    DateTime::parse_from_rfc3339(trimmed)
        .map(|d| d.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%d %H:%M:%S")
                .ok()
                .map(|d| d.and_utc())
        })
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S")
                .ok()
                .map(|d| d.and_utc())
        })
}

fn format_git_time(dt: DateTime<Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
pub struct MineGitRequest {
    pub base_commit: Option<String>,
    pub end_commit: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetFileContext {
    pub path: String,
    pub content: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MinedGitEpisode {
    pub environment_id: i64,
    pub base_commit: String,
    pub end_commit: String,
    pub verify_cmd: Option<String>,
    pub test_patch: String,
    pub code_patch: String,
    pub target_files: Vec<String>,
    pub target_context: Vec<TargetFileContext>,
    pub warnings: Vec<String>,
    pub diff_truncated: bool,
    pub mined_at: String,
}

pub(crate) fn is_lock_or_generated(path: &str) -> bool {
    let lower = path.replace('\\', "/").to_ascii_lowercase();
    let file = lower.rsplit('/').next().unwrap_or("");
    if matches!(
        file,
        "cargo.lock"
            | "package-lock.json"
            | "pnpm-lock.yaml"
            | "yarn.lock"
            | "composer.lock"
            | "poetry.lock"
            | "gemfile.lock"
            | "go.sum"
    ) {
        return true;
    }
    if file.ends_with(".min.js") || file.ends_with(".min.css") || file.ends_with(".map") {
        return true;
    }
    lower.split('/').any(|segment| {
        matches!(
            segment,
            "node_modules" | "target" | "dist" | "build" | "vendor" | ".next" | "__pycache__"
        )
    })
}

pub fn is_test_path(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    let segments: Vec<&str> = lower.split('/').filter(|s| !s.is_empty()).collect();
    if segments
        .iter()
        .any(|s| matches!(*s, "tests" | "test" | "__tests__" | "spec" | "specs"))
    {
        return true;
    }
    let file = segments.last().copied().unwrap_or("");
    if file.starts_with("test_") || file.contains("_test.") || file.contains("_spec.") {
        return true;
    }
    if file.ends_with("_test.rs") || file == "test.rs" || file.ends_with("_tests.rs") {
        return true;
    }
    if file.contains(".test.") || file.contains(".spec.") {
        return true;
    }
    false
}

fn section_path(section: &str) -> Option<String> {
    for line in section.lines() {
        if let Some(rest) = line.strip_prefix("+++ ") {
            let path = rest.trim().trim_matches('"');
            if path != "/dev/null" {
                return Some(path.strip_prefix("b/").unwrap_or(path).to_string());
            }
        }
    }
    for line in section.lines() {
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let mut parts = rest.split_whitespace();
            let _a = parts.next();
            if let Some(b) = parts.next() {
                let b = b.trim_matches('"');
                if b != "/dev/null" {
                    return Some(b.strip_prefix("b/").unwrap_or(b).to_string());
                }
            }
        }
    }
    None
}

pub fn split_diff_sections(diff: &str) -> Vec<(String, String)> {
    let mut sections: Vec<(String, String)> = Vec::new();
    let mut current = String::new();
    let mut current_path: Option<String> = None;
    for line in diff.lines() {
        if line.starts_with("diff --git ") {
            if !current.is_empty() {
                sections.push((
                    current_path.clone().unwrap_or_default(),
                    std::mem::take(&mut current),
                ));
            }
            current.push_str(line);
            current.push('\n');
            current_path = section_path(line);
        } else if !current.is_empty() {
            current.push_str(line);
            current.push('\n');
            if current_path.is_none() && (line.starts_with("+++ ") || line.starts_with("--- ")) {
                current_path = section_path(line);
            }
        }
    }
    if !current.is_empty() {
        sections.push((current_path.unwrap_or_default(), current));
    }
    sections
}

fn section_header_and_hunks(section: &str) -> (String, Vec<String>) {
    let mut header = String::new();
    let mut hunks: Vec<String> = Vec::new();
    let mut current_hunk: Option<String> = None;
    for line in section.lines() {
        if line.starts_with("@@") {
            if let Some(hunk) = current_hunk.take() {
                hunks.push(hunk);
            }
            current_hunk = Some(format!("{line}\n"));
        } else if let Some(hunk) = current_hunk.as_mut() {
            hunk.push_str(line);
            hunk.push('\n');
        } else {
            header.push_str(line);
            header.push('\n');
        }
    }
    if let Some(hunk) = current_hunk {
        hunks.push(hunk);
    }
    (header, hunks)
}

fn parse_hunk_ranges(header: &str) -> Option<(usize, usize, usize, usize)> {
    let inner = header.strip_prefix("@@")?;
    let end = inner.find("@@")?;
    let spec = inner[..end].trim();
    let mut parts = spec.split_whitespace();
    let old = parts.next()?.strip_prefix('-')?;
    let new = parts.next()?.strip_prefix('+')?;
    let parse = |raw: &str| -> Option<(usize, usize)> {
        if let Some((start, count)) = raw.split_once(',') {
            Some((start.parse().ok()?, count.parse().ok()?))
        } else {
            Some((raw.parse().ok()?, 1))
        }
    };
    let (old_start, old_count) = parse(old)?;
    let (new_start, new_count) = parse(new)?;
    Some((old_start, old_count, new_start, new_count))
}

fn count_braces_simple(line: &str, in_block_comment: &mut bool) -> (i32, i32) {
    let bytes = line.as_bytes();
    let mut opens = 0i32;
    let mut closes = 0i32;
    let mut quote: Option<u8> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        if *in_block_comment {
            if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                *in_block_comment = false;
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        let b = bytes[i];
        if let Some(q) = quote {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'/' && i + 1 < bytes.len() {
            if bytes[i + 1] == b'/' {
                break;
            }
            if bytes[i + 1] == b'*' {
                *in_block_comment = true;
                i += 2;
                continue;
            }
        }
        if b == b'\'' {
            if i + 2 < bytes.len() && bytes[i + 1] != b'\\' && bytes[i + 2] == b'\'' {
                i += 3;
                continue;
            }
            if i + 3 < bytes.len() && bytes[i + 1] == b'\\' && bytes[i + 3] == b'\'' {
                i += 4;
                continue;
            }
            i += 1;
            continue;
        }
        if b == b'"' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'{' {
            opens += 1;
        } else if b == b'}' {
            closes += 1;
        }
        i += 1;
    }
    (opens, closes)
}

fn rust_cfg_test_lines(content: &str) -> Vec<bool> {
    let lines: Vec<&str> = content.lines().collect();
    let mut flags = vec![false; lines.len() + 2];
    let mut pending_cfg = false;
    let mut depth: i32 = 0;
    let mut in_block_comment = false;
    for (idx, line) in lines.iter().enumerate() {
        let line_no = idx + 1;
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        let starts_cfg = lower.contains("#[cfg(test)]")
            || lower.contains("#![cfg(test)]")
            || lower.starts_with("#[cfg(test")
            || lower.contains("cfg(all(test")
            || lower.contains("cfg(any(test");
        if starts_cfg {
            pending_cfg = true;
        }
        if pending_cfg || depth > 0 {
            flags[line_no] = true;
        }
        let (opens, closes) = count_braces_simple(line, &mut in_block_comment);
        if pending_cfg {
            if opens > 0 || closes > 0 {
                depth += opens - closes;
                if depth <= 0 {
                    depth = 0;
                    pending_cfg = false;
                }
            } else if depth == 0 && trimmed.ends_with(';') {
                pending_cfg = false;
            }
        } else if depth > 0 {
            depth += opens - closes;
            if depth < 0 {
                depth = 0;
            }
        }
    }
    flags
}

fn hunk_is_rust_test(hunk: &str, cfg_lines: &[bool]) -> bool {
    let Some((old_start, old_count, _new_start, _new_count)) = parse_hunk_ranges(hunk) else {
        return false;
    };
    let mut test_hits = 0usize;
    let mut code_hits = 0usize;
    let mut old_line = old_start;
    let mut added_test_depth: i32 = 0;
    let mut saw_change = false;
    let mut in_block_comment = false;
    for line in hunk.lines().skip(1) {
        if line.starts_with('+') && !line.starts_with("+++") {
            saw_change = true;
            let text_lower = line.to_ascii_lowercase();
            let marker = text_lower.contains("#[cfg(test)]")
                || text_lower.contains("#![cfg(test)]")
                || text_lower.contains("#[test]")
                || text_lower.contains("mod tests");
            let in_cfg = cfg_lines.get(old_line).copied().unwrap_or(false)
                || cfg_lines
                    .get(old_line.saturating_sub(1))
                    .copied()
                    .unwrap_or(false);
            let (opens, closes) = count_braces_simple(line, &mut in_block_comment);
            if marker || in_cfg || added_test_depth > 0 {
                test_hits += 1;
                if marker && opens > closes {
                    added_test_depth += opens - closes;
                } else if added_test_depth > 0 {
                    added_test_depth += opens - closes;
                    if added_test_depth < 0 {
                        added_test_depth = 0;
                    }
                }
            } else {
                code_hits += 1;
            }
        } else if line.starts_with('-') && !line.starts_with("---") {
            saw_change = true;
            let text_lower = line.to_ascii_lowercase();
            let marker = text_lower.contains("#[cfg(test)]")
                || text_lower.contains("#![cfg(test)]")
                || text_lower.contains("#[test]")
                || text_lower.contains("mod tests");
            let in_cfg = cfg_lines.get(old_line).copied().unwrap_or(false);
            if marker || in_cfg {
                test_hits += 1;
            } else {
                code_hits += 1;
            }
            old_line += 1;
        } else if line.starts_with(' ') {
            if added_test_depth > 0 {
                let (opens, closes) = count_braces_simple(line, &mut in_block_comment);
                added_test_depth += opens - closes;
                if added_test_depth < 0 {
                    added_test_depth = 0;
                }
            }
            old_line += 1;
        }
    }
    if !saw_change {
        let end = old_start + old_count.max(1) - 1;
        return (old_start..=end).any(|ln| cfg_lines.get(ln).copied().unwrap_or(false));
    }
    test_hits > 0 && code_hits == 0
}

fn split_test_and_code<F>(diff: &str, mut base_content: F) -> (String, String)
where
    F: FnMut(&str) -> Option<String>,
{
    let mut test_patch = String::new();
    let mut code_patch = String::new();
    for (path, section) in split_diff_sections(diff) {
        if is_test_path(&path) {
            test_patch.push_str(&section);
            continue;
        }
        if !path.to_ascii_lowercase().ends_with(".rs") {
            code_patch.push_str(&section);
            continue;
        }
        let cfg_lines = base_content(&path)
            .map(|content| rust_cfg_test_lines(&content))
            .unwrap_or_default();
        let (header, hunks) = section_header_and_hunks(&section);
        if hunks.is_empty() {
            code_patch.push_str(&section);
            continue;
        }
        let classifications: Vec<bool> = hunks
            .iter()
            .map(|hunk| hunk_is_rust_test(hunk, &cfg_lines))
            .collect();
        if classifications.iter().all(|is_test| *is_test) {
            test_patch.push_str(&section);
        } else if classifications.iter().all(|is_test| !*is_test) {
            code_patch.push_str(&section);
        } else {
            let mut test_section = header.clone();
            let mut code_section = header;
            for (hunk, is_test) in hunks.iter().zip(classifications.iter()) {
                if *is_test {
                    test_section.push_str(hunk);
                } else {
                    code_section.push_str(hunk);
                }
            }
            test_patch.push_str(&test_section);
            code_patch.push_str(&code_section);
        }
    }
    (test_patch, code_patch)
}

fn cap_diff(diff: &str, max_bytes: usize) -> (String, bool) {
    if diff.len() <= max_bytes {
        return (diff.to_string(), false);
    }
    let mut out = String::new();
    for (_, section) in split_diff_sections(diff) {
        if out.len() + section.len() > max_bytes {
            break;
        }
        out.push_str(&section);
    }
    if out.is_empty() {
        let mut end = max_bytes;
        while end > 0 && !diff.is_char_boundary(end) {
            end -= 1;
        }
        out = diff[..end].to_string();
    }
    (out, true)
}

fn touched_paths_from_patch(patch: &str) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut paths = Vec::new();
    for (path, _) in split_diff_sections(patch) {
        let path = path.trim();
        if path.is_empty() || is_lock_or_generated(path) {
            continue;
        }
        if seen.insert(path.to_string()) {
            paths.push(path.to_string());
        }
    }
    paths
}

pub fn collect_target_file_context(
    repo_path: &Path,
    base_commit: &str,
    code_patch: &str,
) -> Result<Vec<TargetFileContext>> {
    let mut out = Vec::new();
    let mut total_chars = 0usize;
    for path in touched_paths_from_patch(code_patch) {
        if out.len() >= MAX_CONTEXT_FILES || total_chars >= MAX_CONTEXT_TOTAL_CHARS {
            break;
        }
        if check_patch_path(&path).is_err() {
            continue;
        }
        let spec = format!("{base_commit}:{path}");
        let output = match git_command(repo_path, &["show", &spec]).output() {
            Ok(output) if output.status.success() => output,
            _ => continue,
        };
        let raw = String::from_utf8_lossy(&output.stdout).to_string();
        let truncated = raw.chars().count() > MAX_CONTEXT_CHARS_PER_FILE;
        let mut content: String = raw.chars().take(MAX_CONTEXT_CHARS_PER_FILE).collect();
        let remaining = MAX_CONTEXT_TOTAL_CHARS.saturating_sub(total_chars);
        if content.chars().count() > remaining {
            content = content.chars().take(remaining).collect();
        }
        total_chars += content.chars().count();
        out.push(TargetFileContext {
            path,
            content,
            truncated,
        });
    }
    Ok(out)
}

pub fn list_repo_files_at_commit(repo_path: &Path, base_commit: &str) -> Result<Vec<String>> {
    let output = run_git(repo_path, &["ls-tree", "-r", "--name-only", base_commit])?;
    let mut files = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let path = line.trim();
        if !path.is_empty() {
            files.push(path.to_string());
        }
    }
    Ok(files)
}

pub fn read_file_at_commit(
    repo_path: &Path,
    base_commit: &str,
    path: &str,
) -> Result<Option<String>> {
    if check_patch_path(path).is_err() {
        return Ok(None);
    }
    let spec = format!("{base_commit}:{path}");
    let output = git_command(repo_path, &["show", &spec])
        .output()
        .context("failed to run git show")?;
    if !output.status.success() {
        return Ok(None);
    }
    Ok(Some(String::from_utf8_lossy(&output.stdout).to_string()))
}

pub fn collect_context_for_paths(
    repo_path: &Path,
    base_commit: &str,
    paths: &[String],
    max_files: usize,
    max_chars_per_file: usize,
    max_total_chars: usize,
) -> Result<Vec<TargetFileContext>> {
    let mut out = Vec::new();
    let mut total_chars = 0usize;
    for path in paths {
        if out.len() >= max_files || total_chars >= max_total_chars {
            break;
        }
        let Some(raw) = read_file_at_commit(repo_path, base_commit, path)? else {
            continue;
        };
        let truncated = raw.chars().count() > max_chars_per_file;
        let mut content: String = raw.chars().take(max_chars_per_file).collect();
        let remaining = max_total_chars.saturating_sub(total_chars);
        if content.chars().count() > remaining {
            content = content.chars().take(remaining).collect();
        }
        total_chars += content.chars().count();
        out.push(TargetFileContext {
            path: path.clone(),
            content,
            truncated,
        });
    }
    Ok(out)
}

const FOCUSED_DIFF_MAX_BYTES: usize = 50 * 1024;
const FOCUSED_DIFF_MAX_FILES: usize = 15;

#[derive(Debug, Clone)]
pub struct PreparedMinedGitEpisode {
    pub environment_id: i64,
    pub base_commit: String,
    pub end_commit: String,
    pub verify_cmd: Option<String>,
    pub test_patch: String,
    pub code_patch: String,
    pub target_files: Vec<String>,
    pub target_context: Vec<TargetFileContext>,
    pub warnings: Vec<String>,
    pub diff_truncated: bool,
}

fn select_focused_single_commit(
    repo_path: &Path,
    base_commit: &str,
    end_commit: &str,
) -> Result<Option<(String, String)>> {
    let range = format!("{base_commit}..{end_commit}");
    let output = run_git(repo_path, &["rev-list", "--reverse", &range])?;
    let commits: Vec<String> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect();
    if commits.len() <= 1 {
        return Ok(None);
    }
    let mut best_with_tests: Option<(usize, String, String)> = None;
    let mut best_code_only: Option<(usize, String, String)> = None;
    for sha in commits {
        let parent = match git_text(repo_path, &["rev-parse", &format!("{sha}~1")]) {
            Ok(value) if looks_like_sha(&value) => value,
            _ => continue,
        };
        let diff = match run_git(
            repo_path,
            &["diff", "--no-color", "--no-ext-diff", &parent, &sha],
        ) {
            Ok(output) => String::from_utf8_lossy(&output.stdout).to_string(),
            Err(_) => continue,
        };
        if diff.trim().is_empty() {
            continue;
        }
        let (test_patch, code_patch) = split_test_and_code(&diff, |path| {
            read_file_at_commit(repo_path, &parent, path).ok().flatten()
        });
        if code_patch.trim().is_empty() {
            continue;
        }
        let has_tests = !test_patch.trim().is_empty();
        let score = diff.len();
        let candidate = (score, parent, sha);
        if has_tests {
            if best_with_tests
                .as_ref()
                .map(|best| score < best.0)
                .unwrap_or(true)
            {
                best_with_tests = Some(candidate);
            }
        } else if best_code_only
            .as_ref()
            .map(|best| score < best.0)
            .unwrap_or(true)
        {
            best_code_only = Some(candidate);
        }
    }
    let chosen = best_with_tests.or(best_code_only);
    Ok(chosen.map(|(_, base, end)| (base, end)))
}

/// Phase 2 of mining: resolve commits, diff, split code/tests, and collect
/// context without holding any database connection or lock.
pub fn prepare_mined_git_episode(
    env: &EnvironmentRecord,
    req: &MineGitRequest,
) -> Result<PreparedMinedGitEpisode> {
    let environment_id = env.id;
    let repo_path = env
        .repo_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("environment has no repo_path"))?;
    ensure_git_repo(&repo_path)?;

    let started_raw = spec_string(env, "started_at");
    let ended_raw = spec_string(env, "ended_at");
    let started_at = started_raw.as_deref().and_then(parse_timestamp);
    let ended_at = ended_raw.as_deref().and_then(parse_timestamp);

    let base_override = req
        .base_commit
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let existing_base = env
        .base_commit
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut base_commit = if let Some(sha) = base_override.or(existing_base) {
        sha
    } else {
        let started = started_at.ok_or_else(|| {
            anyhow!("started_at is unavailable; cannot determine base_commit without an override")
        })?;
        let before = format!("--before={}", format_git_time(started));
        let sha = git_text(&repo_path, &["log", &before, "-n", "1", "--format=%H"])?;
        let first = sha.lines().next().unwrap_or("").trim().to_string();
        if !looks_like_sha(&first) {
            return Err(anyhow!(
                "no base_commit found before session start {}",
                format_git_time(started)
            ));
        }
        first
    };
    if !looks_like_sha(&base_commit) {
        return Err(anyhow!("base_commit must be a full commit SHA"));
    }
    run_git(
        &repo_path,
        &["cat-file", "-e", &format!("{base_commit}^{{commit}}")],
    )
    .map_err(|_| anyhow!("base_commit does not exist in repository: {base_commit}"))?;

    let end_override = req
        .end_commit
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let existing_end = env
        .end_commit
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let mut end_commit = if let Some(sha) = end_override.or(existing_end) {
        sha
    } else {
        let started = started_at.ok_or_else(|| {
            anyhow!("started_at is unavailable; cannot determine end_commit without an override")
        })?;
        let window_end = ended_at.unwrap_or(started) + ChronoDuration::minutes(15);
        let after = format!("--after={}", format_git_time(started));
        let before = format!("--before={}", format_git_time(window_end));
        let sha = git_text(
            &repo_path,
            &["log", &after, &before, "-n", "1", "--format=%H"],
        )?;
        let mut chosen = sha.lines().next().unwrap_or("").trim().to_string();
        if !looks_like_sha(&chosen) {
            let head = git_text(&repo_path, &["log", "-n", "1", "--format=%H%x09%cI"])?;
            let mut parts = head.splitn(2, '\t');
            let head_sha = parts.next().unwrap_or("").trim();
            let committed_at = parts.next().and_then(parse_timestamp);
            let reference = ended_at.unwrap_or(started);
            let within = committed_at
                .map(|dt| (dt - reference).num_seconds().abs() <= 2 * 60 * 60)
                .unwrap_or(false);
            if looks_like_sha(head_sha) && within {
                chosen = head_sha.to_string();
            } else {
                return Err(anyhow!(
                    "no_end_commit_in_window: no commit found between {} and {} and HEAD is not within 2 hours of session end",
                    format_git_time(started),
                    format_git_time(window_end)
                ));
            }
        }
        chosen
    };
    if !looks_like_sha(&end_commit) {
        return Err(anyhow!("end_commit must be a full commit SHA"));
    }
    run_git(
        &repo_path,
        &["cat-file", "-e", &format!("{end_commit}^{{commit}}")],
    )
    .map_err(|_| anyhow!("end_commit does not exist in repository: {end_commit}"))?;

    let mut warnings = Vec::new();
    let mut range = format!("{base_commit}..{end_commit}");
    let mut raw_diff = {
        let output = run_git(&repo_path, &["diff", "--no-color", "--no-ext-diff", &range])?;
        String::from_utf8_lossy(&output.stdout).to_string()
    };
    let changed_files = split_diff_sections(&raw_diff).len();
    if raw_diff.len() > FOCUSED_DIFF_MAX_BYTES || changed_files > FOCUSED_DIFF_MAX_FILES {
        let commit_count = run_git(&repo_path, &["rev-list", &range])?
            .stdout
            .split(|byte| *byte == b'\n')
            .filter(|line| !line.is_empty())
            .count();
        if commit_count > 1 {
            if let Some((focused_base, focused_end)) =
                select_focused_single_commit(&repo_path, &base_commit, &end_commit)?
            {
                warnings.push(format!(
                    "narrowed commit range {}..{} to focused single commit {}..{}",
                    &base_commit[..12.min(base_commit.len())],
                    &end_commit[..12.min(end_commit.len())],
                    &focused_base[..12.min(focused_base.len())],
                    &focused_end[..12.min(focused_end.len())]
                ));
                base_commit = focused_base;
                end_commit = focused_end;
                range = format!("{base_commit}..{end_commit}");
                raw_diff = {
                    let output =
                        run_git(&repo_path, &["diff", "--no-color", "--no-ext-diff", &range])?;
                    String::from_utf8_lossy(&output.stdout).to_string()
                };
            }
        }
    }
    let (diff, diff_truncated) = cap_diff(&raw_diff, MAX_DIFF_BYTES);
    if diff_truncated {
        warnings.push(format!(
            "diff exceeded {} bytes and was truncated at a file boundary",
            MAX_DIFF_BYTES
        ));
    }
    let (test_patch, code_patch) = split_test_and_code(&diff, |path| {
        read_file_at_commit(&repo_path, &base_commit, path)
            .ok()
            .flatten()
    });
    if code_patch.trim().is_empty() {
        return Err(anyhow!(
            "mined commit range produced an empty code_patch; select a commit range with code changes"
        ));
    }
    let target_files = touched_paths_from_patch(&code_patch);
    let target_context = collect_target_file_context(&repo_path, &base_commit, &code_patch)?;
    Ok(PreparedMinedGitEpisode {
        environment_id,
        base_commit,
        end_commit,
        verify_cmd: env.verify_cmd.clone(),
        test_patch,
        code_patch,
        target_files,
        target_context,
        warnings,
        diff_truncated,
    })
}

/// Phase 3 of mining: persist the prepared episode while holding the database
/// connection only for the write and checklist refresh.
pub fn persist_mined_git_episode(
    conn: &Connection,
    prepared: PreparedMinedGitEpisode,
) -> Result<MinedGitEpisode> {
    let now = now_rfc3339();
    conn.execute(
        "UPDATE environments
         SET base_commit = ?1, end_commit = ?2, test_patch = ?3, code_patch = ?4,
             fail_to_pass_verified = 0, last_verified_at = NULL,
             status = CASE
                 WHEN status = 'verified' AND verify_cmd IS NOT NULL AND trim(verify_cmd) != '' THEN 'ready'
                 WHEN status = 'verified' THEN 'candidate'
                 ELSE status
             END,
             updated_at = ?5
         WHERE id = ?6",
        params![
            prepared.base_commit,
            prepared.end_commit,
            prepared.test_patch,
            prepared.code_patch,
            now,
            prepared.environment_id
        ],
    )?;
    let _ = refresh_checklist(conn, prepared.environment_id)?;
    Ok(MinedGitEpisode {
        environment_id: prepared.environment_id,
        base_commit: prepared.base_commit,
        end_commit: prepared.end_commit,
        verify_cmd: prepared.verify_cmd,
        test_patch: prepared.test_patch,
        code_patch: prepared.code_patch,
        target_files: prepared.target_files,
        target_context: prepared.target_context,
        warnings: prepared.warnings,
        diff_truncated: prepared.diff_truncated,
        mined_at: now,
    })
}

/// Convenience wrapper for tests and internal callers that already hold the
/// connection: load the environment, mine outside any lock, then persist.
#[allow(dead_code)]
pub fn mine_git_episode(
    conn: &Connection,
    environment_id: i64,
    req: &MineGitRequest,
) -> Result<MinedGitEpisode> {
    let env = get_environment(conn, environment_id)?
        .ok_or_else(|| anyhow!("environment {environment_id} not found"))?;
    let prepared = prepare_mined_git_episode(&env, req)?;
    persist_mined_git_episode(conn, prepared)
}

fn check_patch_path(raw: &str) -> Result<()> {
    let trimmed = raw.trim().trim_matches('"');
    if trimmed.is_empty() || trimmed == "/dev/null" {
        return Ok(());
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(anyhow!("patch contains an absolute path: {trimmed}"));
    }
    if trimmed.as_bytes().get(1) == Some(&b':') {
        return Err(anyhow!("patch contains a drive-prefixed path: {trimmed}"));
    }
    for segment in trimmed.split(['/', '\\']) {
        if segment == ".." {
            return Err(anyhow!(
                "patch contains a path traversal segment: {trimmed}"
            ));
        }
    }
    Ok(())
}

/// Reject patches with path traversal, absolute paths, NUL bytes, or symlink
/// mode changes before any worktree is created.
pub fn validate_patch_safety(patch: &str) -> Result<()> {
    if patch.contains('\0') {
        return Err(anyhow!("patch contains a NUL byte"));
    }
    for line in patch.lines() {
        if line.contains("mode 120000") || line.contains("120000") && line.starts_with("index ") {
            return Err(anyhow!("patch contains a symlink mode change (120000)"));
        }
        if let Some(rest) = line.strip_prefix("diff --git ") {
            let parts: Vec<&str> = rest.split_whitespace().collect();
            if parts.len() >= 2 {
                for part in [parts[0], parts[1]] {
                    let path = part
                        .trim_matches('"')
                        .strip_prefix("a/")
                        .or_else(|| part.trim_matches('"').strip_prefix("b/"))
                        .unwrap_or(part.trim_matches('"'));
                    check_patch_path(path)?;
                }
            }
        } else if let Some(rest) = line
            .strip_prefix("--- ")
            .or_else(|| line.strip_prefix("+++ "))
        {
            let path = rest
                .split('\t')
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches('"');
            let path = path
                .strip_prefix("a/")
                .or_else(|| path.strip_prefix("b/"))
                .unwrap_or(path);
            if path != "/dev/null" {
                check_patch_path(path)?;
            }
        } else if let Some(rest) = line
            .strip_prefix("rename from ")
            .or_else(|| line.strip_prefix("rename to "))
            .or_else(|| line.strip_prefix("copy from "))
            .or_else(|| line.strip_prefix("copy to "))
        {
            check_patch_path(rest)?;
        }
    }
    Ok(())
}

pub struct WorktreeGuard {
    repo_path: PathBuf,
    worktree_path: PathBuf,
}

impl WorktreeGuard {
    pub fn create(repo_path: &Path, base_commit: &str) -> Result<Self> {
        ensure_git_repo(repo_path)?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let counter = WORKTREE_COUNTER.fetch_add(1, Ordering::SeqCst);
        let worktree_path = std::env::temp_dir().join(format!(
            "palinex-worktree-{}-{}-{}",
            std::process::id(),
            counter,
            nonce
        ));
        if worktree_path.exists() {
            let _ = std::fs::remove_dir_all(&worktree_path);
        }
        let path_str = worktree_path.to_string_lossy().to_string();
        let output = {
            let _lock = WORKTREE_GIT_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            git_command(
                repo_path,
                &[
                    "worktree",
                    "add",
                    "--detach",
                    "--quiet",
                    &path_str,
                    base_commit,
                ],
            )
            .output()
            .context("failed to run git worktree add")?
        };
        if !output.status.success() {
            let _ = std::fs::remove_dir_all(&worktree_path);
            return Err(anyhow!(
                "git worktree add failed: {}",
                String::from_utf8_lossy(&output.stderr)
                    .trim()
                    .chars()
                    .take(400)
                    .collect::<String>()
            ));
        }
        Ok(Self {
            repo_path: repo_path.to_path_buf(),
            worktree_path,
        })
    }

    pub fn path(&self) -> &Path {
        &self.worktree_path
    }
}

impl Drop for WorktreeGuard {
    fn drop(&mut self) {
        let path_str = self.worktree_path.to_string_lossy().to_string();
        let _lock = WORKTREE_GIT_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let _ = git_command(
            &self.repo_path,
            &["worktree", "remove", "--force", &path_str],
        )
        .output();
        if self.worktree_path.exists() {
            let _ = std::fs::remove_dir_all(&self.worktree_path);
        }
        let _ = git_command(&self.repo_path, &["worktree", "prune"]).output();
    }
}

pub(crate) fn validate_verify_cmd(verify_cmd: &str) -> Result<()> {
    let trimmed = verify_cmd.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("verify_cmd must not be empty"));
    }
    if verify_cmd.contains('\0') {
        return Err(anyhow!("verify_cmd must not contain NUL bytes"));
    }
    let lower = trimmed.to_lowercase();
    if lower.contains("cd /")
        || lower.contains("cd \\")
        || lower.contains("cd \"/")
        || lower.contains("cd \"c:")
        || lower.contains("cd c:")
        || lower.contains("set-location ")
    {
        return Err(anyhow!(
            "verify_cmd must run inside the isolated worktree without changing to an external directory"
        ));
    }
    Ok(())
}

struct OutputCapture {
    head: Vec<u8>,
    tail: Vec<u8>,
    total: usize,
}

impl OutputCapture {
    fn new() -> Self {
        Self {
            head: Vec::new(),
            tail: Vec::new(),
            total: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.total += bytes.len();
        let head_limit = MAX_OUTPUT_BYTES / 2;
        if self.head.len() < head_limit {
            let take = (head_limit - self.head.len()).min(bytes.len());
            self.head.extend_from_slice(&bytes[..take]);
            if take == bytes.len() {
                return;
            }
            self.push_tail(&bytes[take..]);
        } else {
            self.push_tail(bytes);
        }
    }

    fn push_tail(&mut self, bytes: &[u8]) {
        let tail_limit = MAX_OUTPUT_BYTES / 2;
        self.tail.extend_from_slice(bytes);
        if self.tail.len() > tail_limit {
            let excess = self.tail.len() - tail_limit;
            self.tail.drain(..excess);
        }
    }

    fn render(&self) -> String {
        if self.total <= MAX_OUTPUT_BYTES {
            let mut combined = self.head.clone();
            combined.extend_from_slice(&self.tail);
            String::from_utf8_lossy(&combined).to_string()
        } else {
            let mut combined = self.head.clone();
            combined.extend_from_slice(b"\n...[output truncated]...\n");
            combined.extend_from_slice(&self.tail);
            String::from_utf8_lossy(&combined).to_string()
        }
    }
}

fn spawn_capture_thread<R: Read + Send + 'static>(
    mut reader: R,
    capture: Arc<Mutex<OutputCapture>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if let Ok(mut guard) = capture.lock() {
                        guard.push(&buf[..n]);
                    }
                }
                Err(_) => break,
            }
        }
    })
}

static DOCKER_AVAILABLE_CACHE: OnceLock<Mutex<Option<(Instant, bool)>>> = OnceLock::new();
const DOCKER_AVAILABLE_TTL: Duration = Duration::from_secs(60);

/// Cached Docker daemon probe. `docker info` is slow (often >1s), so repeated
/// status checks reuse the boolean result for 60 seconds.
pub(crate) fn docker_available() -> bool {
    let cache = DOCKER_AVAILABLE_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock() {
        if let Some((checked_at, available)) = *guard {
            if checked_at.elapsed() < DOCKER_AVAILABLE_TTL {
                return available;
            }
        }
    }
    let available = probe_docker_daemon();
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((Instant::now(), available));
    }
    available
}

fn probe_docker_daemon() -> bool {
    let mut child = match crate::process::command("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return false,
    };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if started.elapsed() >= Duration::from_millis(1500) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(_) => return false,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CommandRun {
    pub(crate) exit_code: Option<i32>,
    pub(crate) timed_out: bool,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
    pub(crate) execution_mode: String,
}

pub fn is_environment_setup_failure(exit_code: Option<i32>, stdout: &str, stderr: &str) -> bool {
    if matches!(exit_code, Some(127) | Some(9009)) {
        return true;
    }
    let combined = format!("{stdout}\n{stderr}").to_lowercase();
    const MARKERS: &[&str] = &[
        "no module named",
        "modulenotfounderror",
        "command not found",
        "not recognized as an internal or external command",
        "cannot find the path specified",
        "no such file or directory",
        "permission denied",
        "error: no such subcommand",
        "no such subcommand",
        "cannot find module",
        "executable file not found",
        "the system cannot find the file specified",
    ];
    MARKERS.iter().any(|marker| combined.contains(marker))
}

pub(crate) fn run_shell_command_with_env(
    dir: &Path,
    verify_cmd: &str,
    timeout_secs: u64,
    prefer_docker: bool,
    extra_envs: &[(String, String)],
) -> Result<CommandRun> {
    validate_verify_cmd(verify_cmd)?;
    let timeout = Duration::from_secs(timeout_secs.clamp(1, 180));
    let use_docker = prefer_docker && docker_available();
    let execution_mode = if use_docker {
        EXECUTION_MODE_DOCKER
    } else {
        EXECUTION_MODE_LOCAL_WORKTREE
    };
    let rewritten_cmd = if !use_docker {
        extra_envs
            .iter()
            .find(|(key, _)| key == "VIRTUAL_ENV")
            .map(|(_, venv)| {
                super::backend::rewrite_relative_venv_paths_with_dir(verify_cmd, Path::new(venv))
            })
    } else {
        None
    };
    let effective_cmd = rewritten_cmd.as_deref().unwrap_or(verify_cmd);
    let mut cmd = if use_docker {
        let image = std::env::var("PALINEX_DOCKER_IMAGE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "python:3.12-slim".to_string());
        let mount = format!("{}:/workspace", dir.to_string_lossy());
        let mut c = crate::process::command("docker");
        c.args([
            "run",
            "--rm",
            "--network=none",
            "--cpus=2",
            "--memory=2g",
            "-v",
            &mount,
            "-w",
            "/workspace",
            &image,
            "sh",
            "-c",
            effective_cmd,
        ]);
        c
    } else if cfg!(windows) {
        let mut c = crate::process::command("cmd");
        c.arg("/C").arg(effective_cmd);
        c
    } else {
        let mut c = crate::process::command("sh");
        c.arg("-c").arg(effective_cmd);
        c
    };
    cmd.current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GIT_OPTIONAL_LOCKS", "0");
    if !use_docker {
        for (key, value) in extra_envs {
            cmd.env(key, value);
        }
    }
    let started = Instant::now();
    let mut child = cmd
        .spawn()
        .with_context(|| format!("failed to start verify command: {verify_cmd}"))?;
    let stdout_capture = Arc::new(Mutex::new(OutputCapture::new()));
    let stderr_capture = Arc::new(Mutex::new(OutputCapture::new()));
    let stdout_handle = child
        .stdout
        .take()
        .map(|out| spawn_capture_thread(out, stdout_capture.clone()));
    let stderr_handle = child
        .stderr
        .take()
        .map(|err| spawn_capture_thread(err, stderr_capture.clone()));
    let mut timed_out = false;
    let exit_status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if started.elapsed() >= timeout {
                    timed_out = true;
                    #[cfg(windows)]
                    {
                        let pid = child.id().to_string();
                        let _ = crate::process::command("taskkill")
                            .args(["/F", "/T", "/PID", &pid])
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                    }
                    let _ = child.kill();
                    break child.wait().ok();
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break None,
        }
    };
    if let Some(handle) = stdout_handle {
        let _ = handle.join();
    }
    if let Some(handle) = stderr_handle {
        let _ = handle.join();
    }
    let stdout = stdout_capture.lock().unwrap().render();
    let stderr = stderr_capture.lock().unwrap().render();
    let exit_code = exit_status.and_then(|s| s.code());
    Ok(CommandRun {
        exit_code: if timed_out {
            exit_code.or(Some(-1))
        } else {
            exit_code
        },
        timed_out,
        stdout,
        stderr,
        execution_mode: execution_mode.to_string(),
    })
}

pub(crate) fn apply_patch(worktree: &Path, patch: &str, label: &str) -> Result<()> {
    if patch.trim().is_empty() {
        return Ok(());
    }
    let normalized = if patch.ends_with('\n') {
        patch.to_string()
    } else {
        format!("{patch}\n")
    };
    let patch_file = worktree.join(format!(".palinex-{label}.patch"));
    std::fs::write(&patch_file, normalized.as_bytes())?;
    let patch_arg = patch_file.to_string_lossy().to_string();
    let check = git_command(
        worktree,
        &[
            "apply",
            "--check",
            "--recount",
            "--whitespace=nowarn",
            &patch_arg,
        ],
    )
    .output()
    .context("failed to run git apply --check")?;
    if !check.status.success() {
        let _ = std::fs::remove_file(&patch_file);
        return Err(anyhow!(
            "git apply --check failed for {label}: {}",
            String::from_utf8_lossy(&check.stderr)
                .trim()
                .chars()
                .take(400)
                .collect::<String>()
        ));
    }
    let apply = git_command(
        worktree,
        &["apply", "--recount", "--whitespace=nowarn", &patch_arg],
    )
    .output()
    .context("failed to run git apply")?;
    let _ = std::fs::remove_file(&patch_file);
    if !apply.status.success() {
        return Err(anyhow!(
            "git apply failed for {label}: {}",
            String::from_utf8_lossy(&apply.stderr)
                .trim()
                .chars()
                .take(400)
                .collect::<String>()
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PatchExecutionResult {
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

fn tail_text(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    text.chars().skip(count - max_chars).collect()
}

fn patch_result_from_backend(result: BackendExecuteResult) -> PatchExecutionResult {
    PatchExecutionResult {
        patch_applied: result.patch_applied,
        apply_error: result.apply_error,
        exit_code: result.exit_code,
        timed_out: result.timed_out,
        duration_ms: result.duration_ms,
        stdout_tail: tail_text(&result.stdout_tail, 8_000),
        stderr_tail: tail_text(&result.stderr_tail, 8_000),
        execution_mode: result.execution_mode,
        forwarded_envs: result.forwarded_envs,
        preview_url: result.preview_url,
    }
}

/// Execute a candidate patch in an isolated backend (local worktree by default,
/// local Docker or remote sandbox API when selected).
pub fn execute_patch_in_worktree(
    repo_path: &Path,
    base_commit: &str,
    test_patch: &str,
    candidate_patch: &str,
    verify_cmd: &str,
    timeout_secs: Option<u64>,
) -> Result<PatchExecutionResult> {
    validate_verify_cmd(verify_cmd)?;
    validate_patch_safety(test_patch)?;
    validate_patch_safety(candidate_patch)?;
    if candidate_patch.trim().is_empty() {
        return Ok(PatchExecutionResult {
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
    let backend = default_backend(false);
    let request = BackendExecuteRequest {
        repo_path: repo_path.to_path_buf(),
        base_commit: base_commit.to_string(),
        test_patch: test_patch.to_string(),
        candidate_patch: Some(candidate_patch.to_string()),
        verify_cmd: verify_cmd.to_string(),
        timeout_secs: timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS),
    };
    let result = backend.execute(&request)?;
    Ok(patch_result_from_backend(result))
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct VerifyGateRequest {
    pub confirm_execution: bool,
    pub timeout_secs: Option<u64>,
    pub prefer_docker: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentVerification {
    pub id: i64,
    pub environment_id: i64,
    pub base_commit: String,
    pub end_commit: Option<String>,
    pub verify_cmd: String,
    pub execution_mode: String,
    pub test_patch: Option<String>,
    pub code_patch: Option<String>,
    pub fail_before_exit: Option<i64>,
    pub fail_before_output: Option<String>,
    pub pass_after_exit: Option<i64>,
    pub pass_after_output: Option<String>,
    pub verified_fail_to_pass: bool,
    pub duration_ms: i64,
    pub error_message: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifyGateResponse {
    #[serde(flatten)]
    pub verification: EnvironmentVerification,
    pub environment_status: String,
    pub independently_verified: bool,
    #[serde(default)]
    pub forwarded_envs: Vec<String>,
    #[serde(default)]
    pub preview_url: Option<String>,
}

fn combine_output(stdout: &str, stderr: &str) -> String {
    if stderr.trim().is_empty() {
        stdout.to_string()
    } else if stdout.trim().is_empty() {
        stderr.to_string()
    } else {
        format!("{stdout}\n--- stderr ---\n{stderr}")
    }
}

fn row_to_verification(row: &rusqlite::Row<'_>) -> rusqlite::Result<EnvironmentVerification> {
    Ok(EnvironmentVerification {
        id: row.get(0)?,
        environment_id: row.get(1)?,
        base_commit: row.get(2)?,
        end_commit: row.get(3)?,
        verify_cmd: row.get(4)?,
        execution_mode: row.get(5)?,
        test_patch: row.get(6)?,
        code_patch: row.get(7)?,
        fail_before_exit: row.get(8)?,
        fail_before_output: row.get(9)?,
        pass_after_exit: row.get(10)?,
        pass_after_output: row.get(11)?,
        verified_fail_to_pass: row.get::<_, i64>(12)? != 0,
        duration_ms: row.get(13)?,
        error_message: row.get(14)?,
        created_at: row.get(15)?,
    })
}

const VERIFICATION_SELECT: &str = "SELECT id, environment_id, base_commit, end_commit, verify_cmd,
    execution_mode, test_patch, code_patch, fail_before_exit, fail_before_output,
    pass_after_exit, pass_after_output, verified_fail_to_pass, duration_ms, error_message,
    created_at FROM environment_verifications";

pub fn list_verifications(
    conn: &Connection,
    environment_id: i64,
) -> Result<Vec<EnvironmentVerification>> {
    let sql = format!(
        "{VERIFICATION_SELECT} WHERE environment_id = ?1 ORDER BY created_at DESC, id DESC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![environment_id], row_to_verification)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

#[derive(Debug, Clone)]
pub struct PreparedVerification {
    pub environment_id: i64,
    pub base_commit: String,
    pub end_commit: Option<String>,
    pub verify_cmd: String,
    pub execution_mode: String,
    pub test_patch: String,
    pub code_patch: String,
    pub fail_before_exit: Option<i64>,
    pub fail_before_output: Option<String>,
    pub pass_after_exit: Option<i64>,
    pub pass_after_output: Option<String>,
    pub verified_fail_to_pass: bool,
    pub duration_ms: i64,
    pub error_message: Option<String>,
    pub forwarded_envs: Vec<String>,
    pub preview_url: Option<String>,
}

/// Phase 2 of verification: validate inputs, create isolated worktrees, and
/// run fail-before/pass-after commands without any database lock.
pub fn prepare_fail_to_pass(
    env: &EnvironmentRecord,
    req: &VerifyGateRequest,
) -> Result<PreparedVerification> {
    if !req.confirm_execution {
        return Err(anyhow!("confirm_execution must be true"));
    }
    let environment_id = env.id;
    let repo_path = env
        .repo_path
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("environment has no repo_path"))?;
    let base_commit = env
        .base_commit
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("environment has no base_commit; run mine-git first"))?
        .to_string();
    let verify_cmd = env
        .verify_cmd
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("environment has no verify_cmd"))?
        .to_string();
    validate_verify_cmd(&verify_cmd)?;
    let code_patch = env.code_patch.clone().unwrap_or_default();
    if code_patch.trim().is_empty() {
        return Err(anyhow!(
            "environment has no code_patch; run mine-git before verify-gate"
        ));
    }
    let test_patch = env.test_patch.clone().unwrap_or_default();
    validate_patch_safety(&test_patch)?;
    validate_patch_safety(&code_patch)?;
    ensure_git_repo(&repo_path)?;
    run_git(
        &repo_path,
        &["cat-file", "-e", &format!("{base_commit}^{{commit}}")],
    )
    .map_err(|_| anyhow!("base_commit does not exist in repository: {base_commit}"))?;
    let timeout_secs = req.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS);
    let prefer_docker = req.prefer_docker.unwrap_or(false);
    let started = Instant::now();
    let mut error_messages: Vec<String> = Vec::new();
    let backend = default_backend(prefer_docker);
    let mut forwarded_envs: Vec<String> = Vec::new();
    let mut preview_url: Option<String> = None;
    let mut execution_mode = if prefer_docker && docker_available() {
        EXECUTION_MODE_DOCKER.to_string()
    } else {
        EXECUTION_MODE_LOCAL_WORKTREE.to_string()
    };

    // Phase A: fail-before.
    let mut fail_before_exit: Option<i64> = None;
    let mut fail_before_output: Option<String> = None;
    let mut fail_before_setup_failure = false;
    let fail_before_request = BackendExecuteRequest {
        repo_path: repo_path.clone(),
        base_commit: base_commit.clone(),
        test_patch: test_patch.clone(),
        candidate_patch: None,
        verify_cmd: verify_cmd.clone(),
        timeout_secs,
    };
    match backend.execute(&fail_before_request) {
        Ok(result) => {
            execution_mode = result.execution_mode.clone();
            for env in &result.forwarded_envs {
                if !forwarded_envs.contains(env) {
                    forwarded_envs.push(env.clone());
                }
            }
            if result.preview_url.is_some() {
                preview_url = result.preview_url.clone();
            }
            if !result.patch_applied {
                error_messages.push(format!(
                    "test_patch apply failed: {}",
                    result.apply_error.unwrap_or_default()
                ));
            } else {
                fail_before_exit = result.exit_code.map(|c| c as i64);
                let combined = combine_output(&result.stdout_tail, &result.stderr_tail);
                fail_before_output = Some(combined.clone());
                if result.timed_out {
                    error_messages.push("fail-before command timed out".to_string());
                } else if result.exit_code != Some(0)
                    && is_environment_setup_failure(
                        result.exit_code,
                        &result.stdout_tail,
                        &result.stderr_tail,
                    )
                {
                    fail_before_setup_failure = true;
                    error_messages.push(format!(
                        "base commit failed due to environment setup error, not a test failure: {}",
                        tail_text(combined.trim(), 600)
                    ));
                }
            }
        }
        Err(err) => error_messages.push(format!("fail-before: {err}")),
    }

    // Phase B: pass-after in a fresh isolated environment.
    let mut pass_after_exit: Option<i64> = None;
    let mut pass_after_output: Option<String> = None;
    let pass_after_request = BackendExecuteRequest {
        repo_path: repo_path.clone(),
        base_commit: base_commit.clone(),
        test_patch: test_patch.clone(),
        candidate_patch: Some(code_patch.clone()),
        verify_cmd: verify_cmd.clone(),
        timeout_secs,
    };
    match backend.execute(&pass_after_request) {
        Ok(result) => {
            execution_mode = result.execution_mode.clone();
            for env in &result.forwarded_envs {
                if !forwarded_envs.contains(env) {
                    forwarded_envs.push(env.clone());
                }
            }
            if result.preview_url.is_some() {
                preview_url = result.preview_url.clone();
            }
            if !result.patch_applied {
                error_messages.push(format!(
                    "code_patch apply failed: {}",
                    result.apply_error.unwrap_or_default()
                ));
            } else {
                pass_after_exit = result.exit_code.map(|c| c as i64);
                pass_after_output = Some(combine_output(&result.stdout_tail, &result.stderr_tail));
                if result.timed_out {
                    error_messages.push("pass-after command timed out".to_string());
                }
            }
        }
        Err(err) => error_messages.push(format!("pass-after: {err}")),
    }

    let verified = !fail_before_setup_failure
        && fail_before_exit.map(|c| c != 0).unwrap_or(false)
        && pass_after_exit == Some(0);
    let duration_ms = started.elapsed().as_millis() as i64;
    let error_message = if error_messages.is_empty() {
        None
    } else {
        Some(error_messages.join("; "))
    };
    Ok(PreparedVerification {
        environment_id,
        base_commit,
        end_commit: env.end_commit.clone(),
        verify_cmd,
        execution_mode,
        test_patch,
        code_patch,
        fail_before_exit,
        fail_before_output,
        pass_after_exit,
        pass_after_output,
        verified_fail_to_pass: verified,
        duration_ms,
        error_message,
        forwarded_envs,
        preview_url,
    })
}

/// Phase 3 of verification: persist the verification row and environment
/// status while holding the database connection only for writes.
pub fn persist_fail_to_pass(
    conn: &Connection,
    prepared: PreparedVerification,
) -> Result<VerifyGateResponse> {
    let now = now_rfc3339();
    let environment_id = prepared.environment_id;
    let verified = prepared.verified_fail_to_pass;
    conn.execute(
        "INSERT INTO environment_verifications (
            environment_id, base_commit, end_commit, verify_cmd, execution_mode,
            test_patch, code_patch, fail_before_exit, fail_before_output,
            pass_after_exit, pass_after_output, verified_fail_to_pass,
            duration_ms, error_message, created_at
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
        params![
            prepared.environment_id,
            prepared.base_commit,
            prepared.end_commit,
            prepared.verify_cmd,
            prepared.execution_mode,
            if prepared.test_patch.is_empty() {
                None
            } else {
                Some(prepared.test_patch.clone())
            },
            Some(prepared.code_patch.clone()),
            prepared.fail_before_exit,
            prepared.fail_before_output,
            prepared.pass_after_exit,
            prepared.pass_after_output,
            if verified { 1 } else { 0 },
            prepared.duration_ms,
            prepared.error_message,
            now
        ],
    )?;
    let verification_id = conn.last_insert_rowid();
    if verified {
        conn.execute(
            "UPDATE environments
             SET status = 'verified', fail_to_pass_verified = 1, last_verified_at = ?1, updated_at = ?2
             WHERE id = ?3",
            params![now, now, environment_id],
        )?;
    } else {
        conn.execute(
            "UPDATE environments
             SET fail_to_pass_verified = 0, last_verified_at = ?1,
                 status = CASE WHEN status = 'verified' THEN 'ready' ELSE status END,
                 updated_at = ?2
             WHERE id = ?3",
            params![now, now, environment_id],
        )?;
    }
    let updated = refresh_checklist(conn, environment_id)?;
    let verification: EnvironmentVerification = conn.query_row(
        &format!("{VERIFICATION_SELECT} WHERE id = ?1"),
        params![verification_id],
        row_to_verification,
    )?;
    Ok(VerifyGateResponse {
        verification,
        environment_status: updated
            .as_ref()
            .map(|e| e.status.clone())
            .unwrap_or_default(),
        independently_verified: updated
            .as_ref()
            .and_then(|e| e.readiness.as_ref())
            .map(|r| r.independently_verified)
            .unwrap_or(false),
        forwarded_envs: prepared.forwarded_envs,
        preview_url: prepared.preview_url,
    })
}

/// Convenience wrapper for tests and internal callers that already hold the
/// connection: load the environment, execute outside any lock, then persist.
#[allow(dead_code)]
pub fn verify_fail_to_pass(
    conn: &Connection,
    environment_id: i64,
    req: &VerifyGateRequest,
) -> Result<VerifyGateResponse> {
    if !req.confirm_execution {
        return Err(anyhow!("confirm_execution must be true"));
    }
    let env = get_environment(conn, environment_id)?
        .ok_or_else(|| anyhow!("environment {environment_id} not found"))?;
    let prepared = prepare_fail_to_pass(&env, req)?;
    persist_fail_to_pass(conn, prepared)
}

pub fn latest_verification(
    conn: &Connection,
    environment_id: i64,
) -> Result<Option<EnvironmentVerification>> {
    let sql = format!(
        "{VERIFICATION_SELECT} WHERE environment_id = ?1 ORDER BY created_at DESC, id DESC LIMIT 1"
    );
    Ok(conn
        .query_row(&sql, params![environment_id], row_to_verification)
        .optional()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environments::discovery::get_environment;
    use rusqlite::Connection;
    use std::fs;
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    const MIGRATIONS: [&str; 4] = [
        include_str!("../../migrations/001_initial.sql"),
        include_str!("../../migrations/007_benchmarks_arena.sql"),
        include_str!("../../migrations/008_environments_lab.sql"),
        include_str!("../../migrations/010_executable_benchmarks.sql"),
    ];

    fn test_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        for sql in MIGRATIONS {
            conn.execute_batch(sql).unwrap();
        }
        crate::database::ensure_environment_execution_columns(&conn).unwrap();
        conn
    }

    fn temp_repo(tag: &str) -> PathBuf {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "palinex_executor_test_{tag}_{}_{}",
            std::process::id(),
            nonce
        ));
        fs::create_dir_all(&dir).unwrap();
        run_git(&dir, &["init", "-q"]).unwrap();
        run_git(&dir, &["config", "user.email", "fixture@example.test"]).unwrap();
        run_git(&dir, &["config", "user.name", "Fixture"]).unwrap();
        dir
    }

    fn commit(dir: &Path, files: &[(&str, &str)], message: &str, date: &str) -> String {
        for (path, content) in files {
            let full = dir.join(path);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(full, content).unwrap();
        }
        run_git(dir, &["add", "-A"]).unwrap();
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["commit", "-q", "-m", message])
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date)
            .status()
            .unwrap();
        assert!(status.success());
        git_text(dir, &["rev-parse", "HEAD"]).unwrap()
    }

    const BUGGY: &str = "def add(a, b):\n    return a - b\n";
    const FIXED: &str = "def add(a, b):\n    return a + b\n";
    const WRONG: &str = "def add(a, b):\n    return a * b\n";
    const TEST_FILE: &str = "import unittest\nfrom calc import add\n\nclass TestCalc(unittest.TestCase):\n    def test_add(self):\n        self.assertEqual(add(2, 3), 5)\n\nif __name__ == '__main__':\n    unittest.main()\n";
    const VERIFY_CMD: &str = "python -m unittest test_calc";

    struct EpisodeFixture {
        repo: PathBuf,
        base: String,
        end: String,
    }

    impl Drop for EpisodeFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.repo);
        }
    }

    fn make_episode_repo(tag: &str, end_code: &str, include_test: bool) -> EpisodeFixture {
        let repo = temp_repo(tag);
        let base = commit(
            &repo,
            &[("calc.py", BUGGY)],
            "base buggy implementation",
            "2026-01-01T10:00:00Z",
        );
        let mut files: Vec<(&str, &str)> = vec![("calc.py", end_code)];
        if include_test {
            files.push(("test_calc.py", TEST_FILE));
        }
        let end = commit(&repo, &files, "session change", "2026-01-02T10:00:00Z");
        EpisodeFixture { repo, base, end }
    }

    fn insert_env(
        conn: &Connection,
        repo: &Path,
        verify_cmd: &str,
        started_at: &str,
        ended_at: &str,
    ) -> i64 {
        let spec = serde_json::json!({
            "started_at": started_at,
            "ended_at": ended_at,
            "objective": "Fix add() so the new unit test passes"
        });
        conn.execute(
            "INSERT INTO environments (
                name, origin, repo_path, language, verify_cmd, readiness_json, spec_json,
                checklist_json, status, docker_available, created_at, updated_at
             ) VALUES ('fixture', 'reconstructed', ?1, 'Python', ?2, '{}', ?3, '[]', 'candidate', 0,
                       '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            params![
                repo.to_string_lossy().to_string(),
                verify_cmd,
                spec.to_string()
            ],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn git_status_clean(repo: &Path) -> bool {
        git_text(repo, &["status", "--porcelain"])
            .map(|s| s.trim().is_empty())
            .unwrap_or(false)
    }

    #[test]
    fn mine_git_episode_extracts_commits_patches_and_context() {
        let fixture = make_episode_repo("mine", FIXED, true);
        let conn = test_conn();
        let env_id = insert_env(
            &conn,
            &fixture.repo,
            VERIFY_CMD,
            "2026-01-01T12:00:00Z",
            "2026-01-02T11:00:00Z",
        );
        let mined = mine_git_episode(&conn, env_id, &MineGitRequest::default()).unwrap();
        assert_eq!(mined.base_commit, fixture.base);
        assert_eq!(mined.end_commit, fixture.end);
        assert!(mined.test_patch.contains("diff --git a/test_calc.py"));
        assert!(!mined.test_patch.contains("diff --git a/calc.py"));
        assert!(mined.code_patch.contains("diff --git a/calc.py"));
        assert!(!mined.code_patch.contains("diff --git a/test_calc.py"));
        assert!(mined.target_files.iter().any(|f| f == "calc.py"));
        let ctx = mined
            .target_context
            .iter()
            .find(|c| c.path == "calc.py")
            .unwrap();
        assert!(ctx.content.contains("a - b"));
        let env = get_environment(&conn, env_id).unwrap().unwrap();
        assert_eq!(env.base_commit.as_deref(), Some(fixture.base.as_str()));
        assert_eq!(env.end_commit.as_deref(), Some(fixture.end.as_str()));
        assert!(env.test_patch.unwrap_or_default().contains("test_calc.py"));
        assert!(env.code_patch.unwrap_or_default().contains("calc.py"));
    }

    #[test]
    fn mine_git_episode_reports_missing_window() {
        let fixture = make_episode_repo("mine_window", FIXED, true);
        let conn = test_conn();
        let env_id = insert_env(
            &conn,
            &fixture.repo,
            VERIFY_CMD,
            "2026-06-01T10:00:00Z",
            "2026-06-01T11:00:00Z",
        );
        conn.execute(
            "UPDATE environments SET base_commit = ?1 WHERE id = ?2",
            params![fixture.base, env_id],
        )
        .unwrap();
        let err = mine_git_episode(&conn, env_id, &MineGitRequest::default()).unwrap_err();
        assert!(err.to_string().contains("no_end_commit_in_window"));
    }

    #[test]
    fn verify_gate_happy_path_persists_proof_and_cleans_worktrees() {
        let fixture = make_episode_repo("gate_happy", FIXED, true);
        let conn = test_conn();
        let env_id = insert_env(
            &conn,
            &fixture.repo,
            VERIFY_CMD,
            "2026-01-01T12:00:00Z",
            "2026-01-02T11:00:00Z",
        );
        mine_git_episode(&conn, env_id, &MineGitRequest::default()).unwrap();
        let result = verify_fail_to_pass(
            &conn,
            env_id,
            &VerifyGateRequest {
                confirm_execution: true,
                timeout_secs: Some(30),
                prefer_docker: Some(false),
            },
        )
        .unwrap();
        assert!(result.verification.verified_fail_to_pass);
        assert_ne!(result.verification.fail_before_exit, Some(0));
        assert_eq!(result.verification.pass_after_exit, Some(0));
        assert_eq!(result.environment_status, "verified");
        assert!(result.independently_verified);
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM environment_verifications", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(count, 1);
        let env = get_environment(&conn, env_id).unwrap().unwrap();
        assert_eq!(env.status, "verified");
        assert!(env.fail_to_pass_verified);
        assert!(env.last_verified_at.is_some());
        let worktrees = git_text(&fixture.repo, &["worktree", "list", "--porcelain"]).unwrap();
        assert_eq!(
            worktrees.matches("worktree ").count(),
            1,
            "temporary worktree should be removed: {worktrees}"
        );
        assert!(git_status_clean(&fixture.repo));
    }

    #[test]
    fn re_mining_invalidates_previously_verified_environment() {
        let fixture = make_episode_repo("remine_invalidate", FIXED, true);
        let conn = test_conn();
        let env_id = insert_env(
            &conn,
            &fixture.repo,
            VERIFY_CMD,
            "2026-01-01T12:00:00Z",
            "2026-01-02T11:00:00Z",
        );
        mine_git_episode(&conn, env_id, &MineGitRequest::default()).unwrap();
        let result = verify_fail_to_pass(
            &conn,
            env_id,
            &VerifyGateRequest {
                confirm_execution: true,
                timeout_secs: Some(30),
                prefer_docker: Some(false),
            },
        )
        .unwrap();
        assert_eq!(result.environment_status, "verified");
        let before = get_environment(&conn, env_id).unwrap().unwrap();
        assert_eq!(before.status, "verified");
        assert!(before.fail_to_pass_verified);
        assert!(before.last_verified_at.is_some());

        // Re-mining rewrites the patches, so stale verification must be cleared.
        mine_git_episode(&conn, env_id, &MineGitRequest::default()).unwrap();
        let after = get_environment(&conn, env_id).unwrap().unwrap();
        assert_eq!(after.status, "ready");
        assert!(!after.fail_to_pass_verified);
        assert!(after.last_verified_at.is_none());
    }

    #[test]
    fn failed_reverification_downgrades_previously_verified_environment() {
        let fixture = make_episode_repo("reverify_fail", FIXED, true);
        let conn = test_conn();
        let env_id = insert_env(
            &conn,
            &fixture.repo,
            VERIFY_CMD,
            "2026-01-01T12:00:00Z",
            "2026-01-02T11:00:00Z",
        );
        mine_git_episode(&conn, env_id, &MineGitRequest::default()).unwrap();
        let result = verify_fail_to_pass(
            &conn,
            env_id,
            &VerifyGateRequest {
                confirm_execution: true,
                timeout_secs: Some(30),
                prefer_docker: Some(false),
            },
        )
        .unwrap();
        assert_eq!(result.environment_status, "verified");
        let wrong_patch = "diff --git a/calc.py b/calc.py\n--- a/calc.py\n+++ b/calc.py\n@@ -1,2 +1,2 @@\n def add(a, b):\n-    return a - b\n+    return a * b\n";
        conn.execute(
            "UPDATE environments SET code_patch = ?1 WHERE id = ?2",
            params![wrong_patch, env_id],
        )
        .unwrap();
        let failed = verify_fail_to_pass(
            &conn,
            env_id,
            &VerifyGateRequest {
                confirm_execution: true,
                timeout_secs: Some(30),
                prefer_docker: Some(false),
            },
        )
        .unwrap();
        assert!(!failed.verification.verified_fail_to_pass);
        assert_eq!(failed.environment_status, "ready");
        let env = get_environment(&conn, env_id).unwrap().unwrap();
        assert_eq!(env.status, "ready");
        assert!(!env.fail_to_pass_verified);
    }

    #[test]
    fn verify_gate_rejects_already_passing_and_broken_fixes() {
        // Already passing at base: C0 has fixed code + test; C1 only changes a comment.
        let repo = temp_repo("gate_false_positive");
        let base = commit(
            &repo,
            &[("calc.py", FIXED), ("test_calc.py", TEST_FILE)],
            "already passing",
            "2026-01-01T10:00:00Z",
        );
        let end = commit(
            &repo,
            &[("calc.py", "def add(a, b):\n    # fixed\n    return a + b\n")],
            "comment only",
            "2026-01-02T10:00:00Z",
        );
        let conn = test_conn();
        let env_id = insert_env(
            &conn,
            &repo,
            VERIFY_CMD,
            "2026-01-01T12:00:00Z",
            "2026-01-02T11:00:00Z",
        );
        conn.execute(
            "UPDATE environments
             SET base_commit = ?1, end_commit = ?2, test_patch = '', code_patch = ?3
             WHERE id = ?4",
            params![
                base,
                end,
                git_text(&repo, &["diff", &format!("{base}..{end}")]).unwrap(),
                env_id
            ],
        )
        .unwrap();
        let result = verify_fail_to_pass(
            &conn,
            env_id,
            &VerifyGateRequest {
                confirm_execution: true,
                timeout_secs: Some(30),
                prefer_docker: Some(false),
            },
        )
        .unwrap();
        assert_eq!(result.verification.fail_before_exit, Some(0));
        assert!(!result.verification.verified_fail_to_pass);
        assert_eq!(result.environment_status, "candidate");
        let _ = fs::remove_dir_all(&repo);

        // Broken fix: base fails, end code is still wrong.
        let fixture = make_episode_repo("gate_broken", WRONG, true);
        let conn = test_conn();
        let env_id = insert_env(
            &conn,
            &fixture.repo,
            VERIFY_CMD,
            "2026-01-01T12:00:00Z",
            "2026-01-02T11:00:00Z",
        );
        mine_git_episode(&conn, env_id, &MineGitRequest::default()).unwrap();
        let result = verify_fail_to_pass(
            &conn,
            env_id,
            &VerifyGateRequest {
                confirm_execution: true,
                timeout_secs: Some(30),
                prefer_docker: Some(false),
            },
        )
        .unwrap();
        assert_ne!(result.verification.fail_before_exit, Some(0));
        assert_ne!(result.verification.pass_after_exit, Some(0));
        assert!(!result.verification.verified_fail_to_pass);
    }

    #[test]
    fn patch_safety_rejects_traversal_absolute_and_symlink_before_worktree() {
        assert!(validate_patch_safety(
            "diff --git a/../escape.txt b/../escape.txt\n--- a/../escape.txt\n+++ b/../escape.txt\n"
        )
        .is_err());
        assert!(validate_patch_safety(
            "diff --git a//etc/passwd b//etc/passwd\n--- /etc/passwd\n+++ /etc/passwd\n"
        )
        .is_err());
        assert!(validate_patch_safety(
            "diff --git a/link b/link\nnew file mode 120000\n--- /dev/null\n+++ b/link\n"
        )
        .is_err());
        let fixture = make_episode_repo("safety", FIXED, true);
        let bad = "diff --git a/../escape.txt b/../escape.txt\n--- a/../escape.txt\n+++ b/../escape.txt\n@@ -0,0 +1 @@\n+evil\n";
        let err =
            execute_patch_in_worktree(&fixture.repo, &fixture.base, "", bad, VERIFY_CMD, Some(5))
                .unwrap_err();
        assert!(err.to_string().contains("traversal"));
        let worktrees = git_text(&fixture.repo, &["worktree", "list", "--porcelain"]).unwrap();
        assert_eq!(worktrees.matches("worktree ").count(), 1);
    }

    #[test]
    fn execute_patch_enforces_timeout_and_cleans_worktree() {
        let repo = temp_repo("timeout");
        let base = commit(
            &repo,
            &[
                ("a.txt", "one\n"),
                ("sleep_check.py", "import time\ntime.sleep(5)\n"),
            ],
            "base",
            "2026-01-01T10:00:00Z",
        );
        let patch =
            "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-one\n+two\n";
        let started = Instant::now();
        let result =
            execute_patch_in_worktree(&repo, &base, "", patch, "python sleep_check.py", Some(2))
                .unwrap();
        assert!(result.patch_applied);
        assert!(result.timed_out);
        assert!(started.elapsed() < Duration::from_secs(15));
        let worktrees = git_text(&repo, &["worktree", "list", "--porcelain"]).unwrap();
        assert_eq_worktree_count(&worktrees);
        assert!(git_status_clean(&repo));
        let _ = fs::remove_dir_all(&repo);
    }

    fn assert_eq_worktree_count(worktrees: &str) {
        assert_eq!(worktrees.matches("worktree ").count(), 1, "{worktrees}");
    }

    #[test]
    fn worktree_guard_removes_directory_on_drop() {
        let fixture = make_episode_repo("guard", FIXED, true);
        let guard = WorktreeGuard::create(&fixture.repo, &fixture.base).unwrap();
        let path = guard.path().to_path_buf();
        assert!(path.exists());
        drop(guard);
        assert!(!path.exists());
        let worktrees = git_text(&fixture.repo, &["worktree", "list", "--porcelain"]).unwrap();
        assert_eq!(worktrees.matches("worktree ").count(), 1);
    }

    #[test]
    fn worktree_guards_create_and_remove_together() {
        let fixture = make_episode_repo("guard_parallel", FIXED, true);
        let repo = fixture.repo.clone();
        let base = fixture.base.clone();
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    let repo = repo.clone();
                    let base = base.clone();
                    scope.spawn(move || {
                        for _ in 0..3 {
                            let guard = WorktreeGuard::create(&repo, &base).unwrap();
                            assert!(guard.path().join("calc.py").exists());
                            drop(guard);
                        }
                    })
                })
                .collect();
            for handle in handles {
                handle.join().unwrap();
            }
        });
        let worktrees = git_text(&fixture.repo, &["worktree", "list", "--porcelain"]).unwrap();
        assert_eq_worktree_count(&worktrees);
        assert!(git_status_clean(&fixture.repo));
    }

    #[test]
    fn mine_git_splits_rust_cfg_test_hunks_and_reports_missing_repo_cleanly() {
        let repo = temp_repo("rust_cfg");
        let _base = commit(
            &repo,
            &[
                (
                    "Cargo.toml",
                    "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\n",
                ),
                (
                    "src/lib.rs",
                    "pub fn add(a: i32, b: i32) -> i32 { a + b }\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn adds() { assert_eq!(add(2, 2), 4); }\n}\n",
                ),
            ],
            "base",
            "2026-01-01T10:00:00Z",
        );
        let _end = commit(
            &repo,
            &[
                (
                    "src/lib.rs",
                    "pub fn add(a: i32, b: i32) -> i32 { a + b }\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn adds() { assert_eq!(add(2, 2), 5); }\n}\n",
                ),
                (
                    "tests/integration.rs",
                    "#[test]\nfn integration_ok() { assert_eq!(2 + 2, 4); }\n",
                ),
            ],
            "test changes",
            "2026-01-02T10:00:00Z",
        );
        let conn = test_conn();
        let env_id = insert_env(
            &conn,
            &repo,
            "cargo test",
            "2026-01-01T12:00:00Z",
            "2026-01-02T11:00:00Z",
        );
        let err = mine_git_episode(&conn, env_id, &MineGitRequest::default()).unwrap_err();
        assert!(
            err.to_string().contains("empty code_patch"),
            "unexpected error: {err}"
        );
        let env = get_environment(&conn, env_id).unwrap().unwrap();
        assert!(env.code_patch.is_none());
        let _ = fs::remove_dir_all(&repo);

        let missing =
            std::env::temp_dir().join(format!("palinex_missing_repo_{}", std::process::id()));
        let conn = test_conn();
        let env_id = insert_env(
            &conn,
            &missing,
            "cargo test",
            "2026-01-01T12:00:00Z",
            "2026-01-02T11:00:00Z",
        );
        let err = mine_git_episode(&conn, env_id, &MineGitRequest::default()).unwrap_err();
        let message = err.to_string();
        assert!(!message.contains(&missing.display().to_string()));
        assert!(message.to_lowercase().contains("does not exist"));
    }

    #[test]
    fn environment_setup_failures_are_distinguished_from_test_failures() {
        assert!(is_environment_setup_failure(
            Some(1),
            "",
            "ModuleNotFoundError: No module named 'pytest'"
        ));
        assert!(is_environment_setup_failure(
            Some(1),
            "",
            "sh: pytest: command not found"
        ));
        assert!(is_environment_setup_failure(
            Some(1),
            "",
            "'pytest' is not recognized as an internal or external command"
        ));
        assert!(is_environment_setup_failure(Some(127), "", ""));
        assert!(is_environment_setup_failure(Some(9009), "", ""));
        assert!(is_environment_setup_failure(
            Some(101),
            "",
            "error: no such subcommand: `test`"
        ));
        assert!(!is_environment_setup_failure(
            Some(1),
            "AssertionError: assert 4 == 5",
            "1 failed, 2 passed"
        ));
        assert!(!is_environment_setup_failure(
            Some(101),
            "test result: FAILED. 3 passed; 1 failed",
            "assertion `left == right` failed"
        ));
        assert!(!is_environment_setup_failure(Some(0), "", ""));
    }

    #[test]
    fn mine_git_selects_focused_single_commit_from_large_multi_commit_range() {
        let repo = temp_repo("focused_commit");
        let base = commit(
            &repo,
            &[("calc.py", BUGGY)],
            "base buggy implementation",
            "2026-01-01T10:00:00Z",
        );
        let mut unrelated_files: Vec<(String, String)> = Vec::new();
        for idx in 0..20 {
            unrelated_files.push((
                format!("docs/file_{idx}.txt"),
                format!("unrelated documentation line {idx}\n"),
            ));
        }
        let mut first_files: Vec<(&str, &str)> = unrelated_files
            .iter()
            .map(|(path, content)| (path.as_str(), content.as_str()))
            .collect();
        first_files.sort_by(|a, b| a.0.cmp(b.0));
        let first = commit(
            &repo,
            &first_files,
            "large unrelated docs commit",
            "2026-01-01T11:00:00Z",
        );
        let second = commit(
            &repo,
            &[("calc.py", FIXED), ("test_calc.py", TEST_FILE)],
            "focused fix and test",
            "2026-01-01T12:00:00Z",
        );
        let conn = test_conn();
        let env_id = insert_env(
            &conn,
            &repo,
            VERIFY_CMD,
            "2026-01-01T10:30:00Z",
            "2026-01-01T12:30:00Z",
        );
        let mined = mine_git_episode(
            &conn,
            env_id,
            &MineGitRequest {
                base_commit: Some(base),
                end_commit: Some(second.clone()),
            },
        )
        .unwrap();
        assert_eq!(mined.base_commit, first);
        assert_eq!(mined.end_commit, second);
        assert!(mined.code_patch.contains("calc.py"));
        assert!(mined.test_patch.contains("test_calc.py"));
        assert!(mined
            .warnings
            .iter()
            .any(|warning| warning.contains("focused single commit")));
        let _ = fs::remove_dir_all(&repo);
    }
}
