//! Safe review, unified diff, apply, and revert engine for optimizer artifacts.

use rusqlite::{params, Connection, OptionalExtension};
use std::fmt;
use std::path::{Path, PathBuf};

pub const OPTIMIZER_BLOCK_START: &str = "<!-- palinex:optimizer:start -->";
pub const OPTIMIZER_BLOCK_END: &str = "<!-- palinex:optimizer:end -->";

#[derive(Debug)]
pub enum ApplyError {
    NotFound(String),
    Conflict(String),
    InvalidPath(String),
    InvalidState(String),
    Io(std::io::Error),
    Db(rusqlite::Error),
    Other(String),
}

impl fmt::Display for ApplyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound(msg) => write!(f, "not found: {msg}"),
            Self::Conflict(msg) => write!(f, "conflict: {msg}"),
            Self::InvalidPath(msg) => write!(f, "invalid path: {msg}"),
            Self::InvalidState(msg) => write!(f, "invalid state: {msg}"),
            Self::Io(err) => write!(f, "filesystem error: {err}"),
            Self::Db(err) => write!(f, "database error: {err}"),
            Self::Other(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for ApplyError {}

impl From<std::io::Error> for ApplyError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<rusqlite::Error> for ApplyError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(value)
    }
}

#[derive(Debug, Clone)]
pub struct PreparedTarget {
    pub proposed_content: String,
    pub previous_content: Option<String>,
    pub diff_text: String,
}

#[derive(Debug, Clone)]
struct ApplyRow {
    id: i64,
    project_id: Option<i64>,
    target_path: String,
    content: String,
    previous_content: Option<String>,
    status: String,
}

/// Validate a relative artifact target path and reject traversal, absolute
/// paths, drive prefixes, alternate data streams, and empty segments.
pub fn validate_relative_target_path(target_path: &str) -> Result<PathBuf, ApplyError> {
    let trimmed = target_path.trim();
    if trimmed.is_empty() {
        return Err(ApplyError::InvalidPath(
            "target_path must not be empty".to_string(),
        ));
    }
    if trimmed.contains('\0') {
        return Err(ApplyError::InvalidPath(
            "target_path must not contain NUL bytes".to_string(),
        ));
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        return Err(ApplyError::InvalidPath(
            "target_path must be relative to the project root".to_string(),
        ));
    }
    if trimmed.as_bytes().get(1) == Some(&b':') {
        return Err(ApplyError::InvalidPath(
            "target_path must not contain a drive prefix".to_string(),
        ));
    }
    let mut out = PathBuf::new();
    for segment in trimmed.split(['/', '\\']) {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(ApplyError::InvalidPath(format!(
                "target_path contains an unsafe segment: {target_path}"
            )));
        }
        if segment.contains(':') {
            return Err(ApplyError::InvalidPath(
                "target_path must not contain ':'".to_string(),
            ));
        }
        out.push(segment);
    }
    if out.as_os_str().is_empty() {
        return Err(ApplyError::InvalidPath(
            "target_path must not be empty".to_string(),
        ));
    }
    Ok(out)
}

pub fn canonical_project_root(root_path: &str) -> Result<PathBuf, ApplyError> {
    let root = Path::new(root_path);
    if !root.exists() {
        return Err(ApplyError::NotFound(format!(
            "project root does not exist: {root_path}"
        )));
    }
    let canonical = std::fs::canonicalize(root)?;
    if !canonical.is_dir() {
        return Err(ApplyError::InvalidPath(format!(
            "project root is not a directory: {root_path}"
        )));
    }
    Ok(canonical)
}

fn ensure_inside_root(root: &Path, candidate: &Path) -> Result<(), ApplyError> {
    if !candidate.starts_with(root) {
        return Err(ApplyError::InvalidPath(
            "resolved path escapes the project root".to_string(),
        ));
    }
    Ok(())
}

fn resolve_existing_target(root: &Path, relative: &Path) -> Result<Option<PathBuf>, ApplyError> {
    let joined = root.join(relative);
    if !joined.exists() {
        return Ok(None);
    }
    let canonical = std::fs::canonicalize(&joined)?;
    ensure_inside_root(root, &canonical)?;
    if canonical.is_dir() {
        return Err(ApplyError::InvalidPath(
            "target_path resolves to a directory".to_string(),
        ));
    }
    Ok(Some(canonical))
}

fn resolve_writable_target(root: &Path, relative: &Path) -> Result<PathBuf, ApplyError> {
    let joined = root.join(relative);
    if joined.exists() {
        let canonical = std::fs::canonicalize(&joined)?;
        ensure_inside_root(root, &canonical)?;
        if canonical.is_dir() {
            return Err(ApplyError::InvalidPath(
                "target_path resolves to a directory".to_string(),
            ));
        }
        return Ok(canonical);
    }
    let parent = joined
        .parent()
        .ok_or_else(|| ApplyError::InvalidPath("target_path has no parent".to_string()))?;
    let mut ancestor = parent;
    while !ancestor.exists() {
        ancestor = ancestor
            .parent()
            .ok_or_else(|| ApplyError::InvalidPath("target parent is invalid".to_string()))?;
    }
    let canonical_ancestor = std::fs::canonicalize(ancestor)?;
    ensure_inside_root(root, &canonical_ancestor)?;
    std::fs::create_dir_all(parent)?;
    let canonical_parent = std::fs::canonicalize(parent)?;
    ensure_inside_root(root, &canonical_parent)?;
    Ok(joined)
}

pub fn merge_preserving_existing(existing: Option<&str>, generated: &str) -> String {
    let generated = generated.trim();
    let Some(existing) = existing else {
        return format!("{generated}\n");
    };
    if existing.trim().is_empty() {
        return format!("{generated}\n");
    }
    let block = format!("{OPTIMIZER_BLOCK_START}\n{generated}\n{OPTIMIZER_BLOCK_END}");
    if let Some(start) = existing.find(OPTIMIZER_BLOCK_START) {
        if let Some(rel_end) = existing[start..].find(OPTIMIZER_BLOCK_END) {
            let end = start + rel_end + OPTIMIZER_BLOCK_END.len();
            let mut merged = String::new();
            merged.push_str(&existing[..start]);
            merged.push_str(&block);
            merged.push_str(&existing[end..]);
            if !merged.ends_with('\n') {
                merged.push('\n');
            }
            return merged;
        }
    }
    let mut merged = existing.trim_end().to_string();
    merged.push_str("\n\n");
    merged.push_str(&block);
    merged.push('\n');
    merged
}

enum DiffOp {
    Equal(String),
    Delete(String),
    Insert(String),
}

fn build_diff_ops(old_lines: &[String], new_lines: &[String]) -> Vec<DiffOp> {
    let n = old_lines.len();
    let m = new_lines.len();
    if n.saturating_mul(m) > 4_000_000 {
        let mut ops = Vec::with_capacity(n + m);
        ops.extend(old_lines.iter().cloned().map(DiffOp::Delete));
        ops.extend(new_lines.iter().cloned().map(DiffOp::Insert));
        return ops;
    }
    let mut lcs = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if old_lines[i] == new_lines[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut ops = Vec::with_capacity(n + m);
    let mut i = 0usize;
    let mut j = 0usize;
    while i < n && j < m {
        if old_lines[i] == new_lines[j] {
            ops.push(DiffOp::Equal(old_lines[i].clone()));
            i += 1;
            j += 1;
        } else if lcs[i + 1][j] >= lcs[i][j + 1] {
            ops.push(DiffOp::Delete(old_lines[i].clone()));
            i += 1;
        } else {
            ops.push(DiffOp::Insert(new_lines[j].clone()));
            j += 1;
        }
    }
    while i < n {
        ops.push(DiffOp::Delete(old_lines[i].clone()));
        i += 1;
    }
    while j < m {
        ops.push(DiffOp::Insert(new_lines[j].clone()));
        j += 1;
    }
    ops
}

fn op_has_old(op: &DiffOp) -> bool {
    matches!(op, DiffOp::Equal(_) | DiffOp::Delete(_))
}

fn op_has_new(op: &DiffOp) -> bool {
    matches!(op, DiffOp::Equal(_) | DiffOp::Insert(_))
}

/// Generate a standard unified diff. Returns an empty string when there are no
/// changes.
pub fn unified_diff(old: Option<&str>, new: &str, path: &str) -> String {
    let old_text = old.unwrap_or("");
    let old_lines: Vec<String> = old_text.lines().map(str::to_string).collect();
    let new_lines: Vec<String> = new.lines().map(str::to_string).collect();
    let ops = build_diff_ops(&old_lines, &new_lines);
    let changed: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter_map(|(idx, op)| (!matches!(op, DiffOp::Equal(_))).then_some(idx))
        .collect();
    if changed.is_empty() {
        return String::new();
    }
    let context = 3usize;
    let mut hunks: Vec<(usize, usize)> = Vec::new();
    for idx in changed {
        let start = idx.saturating_sub(context);
        let end = (idx + context + 1).min(ops.len());
        if let Some(last) = hunks.last_mut() {
            if start <= last.1 {
                last.1 = last.1.max(end);
                continue;
            }
        }
        hunks.push((start, end));
    }
    let display_path = path.replace('\\', "/");
    let mut out = String::new();
    if old.is_none() {
        out.push_str("--- /dev/null\n");
    } else {
        out.push_str(&format!("--- a/{display_path}\n"));
    }
    out.push_str(&format!("+++ b/{display_path}\n"));
    for (start, end) in hunks {
        let before_old = ops[..start].iter().filter(|op| op_has_old(op)).count();
        let before_new = ops[..start].iter().filter(|op| op_has_new(op)).count();
        let old_count = ops[start..end].iter().filter(|op| op_has_old(op)).count();
        let new_count = ops[start..end].iter().filter(|op| op_has_new(op)).count();
        let old_start = if old_count > 0 {
            before_old + 1
        } else {
            before_old
        };
        let new_start = if new_count > 0 {
            before_new + 1
        } else {
            before_new
        };
        out.push_str(&format!(
            "@@ -{old_start},{old_count} +{new_start},{new_count} @@\n"
        ));
        for op in &ops[start..end] {
            match op {
                DiffOp::Equal(line) => {
                    out.push(' ');
                    out.push_str(line);
                    out.push('\n');
                }
                DiffOp::Delete(line) => {
                    out.push('-');
                    out.push_str(line);
                    out.push('\n');
                }
                DiffOp::Insert(line) => {
                    out.push('+');
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
    }
    out
}

/// Prepare a generated artifact against the current target file, preserving
/// existing sections and computing a unified diff. Used at generation time.
pub fn prepare_target_for_generation(
    root_path: &str,
    target_path: &str,
    generated_content: &str,
) -> Result<PreparedTarget, ApplyError> {
    let relative = validate_relative_target_path(target_path)?;
    let root = Path::new(root_path);
    let previous_content = if root.is_dir() {
        let canonical_root = canonical_project_root(root_path)?;
        match resolve_existing_target(&canonical_root, &relative)? {
            Some(existing_path) => {
                let bytes = std::fs::read(existing_path)?;
                let text = String::from_utf8(bytes).map_err(|_| {
                    ApplyError::InvalidState("target file is not valid UTF-8".to_string())
                })?;
                Some(text)
            }
            None => None,
        }
    } else {
        None
    };
    let proposed_content =
        merge_preserving_existing(previous_content.as_deref(), generated_content);
    let diff_text = unified_diff(
        previous_content.as_deref(),
        &proposed_content,
        &target_path.trim().replace('\\', "/"),
    );
    Ok(PreparedTarget {
        proposed_content,
        previous_content,
        diff_text,
    })
}

fn load_apply_row(conn: &Connection, artifact_id: i64) -> Result<ApplyRow, ApplyError> {
    let row = conn
        .query_row(
            "SELECT id, project_id, target_path, content, previous_content, status
             FROM generated_artifacts WHERE id = ?1",
            params![artifact_id],
            |r| {
                Ok(ApplyRow {
                    id: r.get(0)?,
                    project_id: r.get(1)?,
                    target_path: r.get(2)?,
                    content: r.get(3)?,
                    previous_content: r.get(4)?,
                    status: r.get(5)?,
                })
            },
        )
        .optional()?;
    row.ok_or_else(|| ApplyError::NotFound(format!("artifact {artifact_id} not found")))
}

fn project_root_for_artifact(
    conn: &Connection,
    project_id: Option<i64>,
) -> Result<String, ApplyError> {
    let Some(project_id) = project_id else {
        return Err(ApplyError::NotFound(
            "artifact is not linked to a project".to_string(),
        ));
    };
    let root: Option<String> = conn
        .query_row(
            "SELECT root_path FROM projects WHERE id = ?1",
            params![project_id],
            |r| r.get(0),
        )
        .optional()?;
    root.ok_or_else(|| ApplyError::NotFound(format!("project {project_id} not found")))
}

fn check_no_conflict(previous: Option<&str>, current: Option<&str>) -> Result<(), ApplyError> {
    match (previous, current) {
        (None, None) => Ok(()),
        (Some(prev), Some(cur)) if prev == cur => Ok(()),
        _ => Err(ApplyError::Conflict(
            "target file changed since the artifact was generated".to_string(),
        )),
    }
}

/// Apply a draft (or reverted) artifact to its target file after checking for
/// conflicts. Writes only inside the canonical project root.
pub fn apply_artifact(conn: &Connection, artifact_id: i64) -> Result<(), ApplyError> {
    let row = load_apply_row(conn, artifact_id)?;
    if row.status != "draft" && row.status != "reverted" {
        return Err(ApplyError::InvalidState(format!(
            "artifact {artifact_id} cannot be applied from status '{}'",
            row.status
        )));
    }
    let root_path = project_root_for_artifact(conn, row.project_id)?;
    let relative = validate_relative_target_path(&row.target_path)?;
    let root = canonical_project_root(&root_path)?;
    let current = match resolve_existing_target(&root, &relative)? {
        Some(path) => {
            let bytes = std::fs::read(path)?;
            Some(String::from_utf8(bytes).map_err(|_| {
                ApplyError::InvalidState("target file is not valid UTF-8".to_string())
            })?)
        }
        None => None,
    };
    check_no_conflict(row.previous_content.as_deref(), current.as_deref())?;
    let target = resolve_writable_target(&root, &relative)?;
    std::fs::write(&target, row.content.as_bytes())?;
    let now = super::now_rfc3339();
    let updated = conn.execute(
        "UPDATE generated_artifacts
         SET status = 'applied', applied_at = ?1
         WHERE id = ?2 AND status IN ('draft', 'reverted')",
        params![now, row.id],
    );
    match updated {
        Ok(1) => Ok(()),
        Ok(_) => {
            let _ = restore_previous(&target, row.previous_content.as_deref());
            Err(ApplyError::InvalidState(format!(
                "artifact {artifact_id} was modified concurrently"
            )))
        }
        Err(err) => {
            let _ = restore_previous(&target, row.previous_content.as_deref());
            Err(ApplyError::Db(err))
        }
    }
}

fn restore_previous(target: &Path, previous: Option<&str>) -> Result<(), std::io::Error> {
    match previous {
        Some(content) => std::fs::write(target, content.as_bytes()),
        None => match std::fs::remove_file(target) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        },
    }
}

/// Revert an applied artifact. Refuses to overwrite files modified after apply.
pub fn revert_artifact(conn: &Connection, artifact_id: i64) -> Result<(), ApplyError> {
    let row = load_apply_row(conn, artifact_id)?;
    if row.status != "applied" {
        return Err(ApplyError::InvalidState(format!(
            "artifact {artifact_id} cannot be reverted from status '{}'",
            row.status
        )));
    }
    let root_path = project_root_for_artifact(conn, row.project_id)?;
    let relative = validate_relative_target_path(&row.target_path)?;
    let root = canonical_project_root(&root_path)?;
    let current = match resolve_existing_target(&root, &relative)? {
        Some(path) => {
            let bytes = std::fs::read(path)?;
            Some(String::from_utf8(bytes).map_err(|_| {
                ApplyError::InvalidState("target file is not valid UTF-8".to_string())
            })?)
        }
        None => None,
    };
    if current.as_deref() != Some(row.content.as_str()) {
        return Err(ApplyError::Conflict(
            "target file was modified after apply; refusing to revert".to_string(),
        ));
    }
    let target = resolve_writable_target(&root, &relative)?;
    restore_previous(&target, row.previous_content.as_deref())?;
    let updated = conn.execute(
        "UPDATE generated_artifacts
         SET status = 'reverted', applied_at = NULL
         WHERE id = ?1 AND status = 'applied'",
        params![row.id],
    );
    match updated {
        Ok(1) => Ok(()),
        Ok(_) => {
            let _ = std::fs::write(&target, row.content.as_bytes());
            Err(ApplyError::InvalidState(format!(
                "artifact {artifact_id} was modified concurrently"
            )))
        }
        Err(err) => {
            let _ = std::fs::write(&target, row.content.as_bytes());
            Err(ApplyError::Db(err))
        }
    }
}
