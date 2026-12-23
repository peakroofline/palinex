//! Project intelligence, cross-agent handoffs, configuration diagnostics, and
//! abandoned-work recovery. Everything in this module is deterministic, offline,
//! and derived only from local SQLite telemetry plus lightweight metadata checks
//! on disk. User-derived text is redacted before it is emitted.

use anyhow::{anyhow, Result};
use axum::{
    body::Bytes,
    extract::{Path as AxumPath, Query, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use crate::redaction::{RedactionPolicy, Redactor};
use crate::server::AppState;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HandoffBudget {
    Compact,
    Standard,
    Detailed,
}

impl HandoffBudget {
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "compact" => Self::Compact,
            "detailed" => Self::Detailed,
            "standard" => Self::Standard,
            _ => Self::Standard,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Standard => "standard",
            Self::Detailed => "detailed",
        }
    }

    pub fn max_tokens(self) -> usize {
        match self {
            Self::Compact => 400,
            Self::Standard => 1_000,
            Self::Detailed => 2_200,
        }
    }

    pub fn max_chars(self) -> usize {
        self.max_tokens() * 4
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceItem {
    pub kind: String,
    pub summary: String,
    pub timestamp: Option<String>,
    pub evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerifiedCommand {
    pub command: String,
    pub success_count: i64,
    pub failure_count: i64,
    #[serde(default)]
    pub unconfirmed_count: usize,
    pub evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileHotspot {
    pub path: String,
    pub read_count: i64,
    pub edit_count: i64,
    pub session_count: i64,
    pub repeated_read_sessions: i64,
    pub evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecurringBlocker {
    pub signature: String,
    pub sample: String,
    pub occurrences: i64,
    pub session_count: i64,
    pub last_seen: Option<String>,
    pub evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectIntelligence {
    pub project_id: i64,
    pub name: String,
    pub path: String,
    pub last_active_at: Option<String>,
    pub session_count: i64,
    pub active_sources: Vec<String>,
    pub active_models: Vec<String>,
    pub last_objective: Option<String>,
    pub last_session_id: Option<String>,
    pub recent_changes: Vec<EvidenceItem>,
    pub verified_commands: Vec<VerifiedCommand>,
    pub central_files: Vec<FileHotspot>,
    pub known_blockers: Vec<RecurringBlocker>,
    pub unresolved_work: Vec<String>,
    pub existing_instruction_files: Vec<String>,
}

impl ProjectIntelligence {
    pub fn format_cli_summary(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(out, "Project: {} (#{})", self.name, self.project_id);
        let _ = writeln!(out, "Path: {}", self.path);
        let _ = writeln!(
            out,
            "Last active: {}",
            self.last_active_at.as_deref().unwrap_or("unknown")
        );
        let _ = writeln!(
            out,
            "Sessions: {} | Sources: {} | Models: {}",
            self.session_count,
            join_or_none(&self.active_sources),
            join_or_none(&self.active_models)
        );
        if let Some(objective) = self.last_objective.as_deref() {
            let _ = writeln!(out, "Objective: {}", objective);
        }
        if !self.existing_instruction_files.is_empty() {
            let _ = writeln!(
                out,
                "Instruction files: {}",
                self.existing_instruction_files.join(", ")
            );
        }
        if !self.verified_commands.is_empty() {
            let _ = writeln!(out, "\nVerified commands:");
            for cmd in &self.verified_commands {
                if cmd.unconfirmed_count > 0 {
                    let _ = writeln!(
                        out,
                        "- `{}` ({} pass, {} fail, {} unconfirmed)",
                        cmd.command, cmd.success_count, cmd.failure_count, cmd.unconfirmed_count
                    );
                } else {
                    let _ = writeln!(
                        out,
                        "- `{}` ({} pass, {} fail)",
                        cmd.command, cmd.success_count, cmd.failure_count
                    );
                }
            }
        }
        if !self.central_files.is_empty() {
            let _ = writeln!(out, "\nCentral files:");
            for file in &self.central_files {
                let _ = writeln!(
                    out,
                    "- {} ({} read, {} edit, {} session(s), {} repeated-read session(s))",
                    file.path,
                    file.read_count,
                    file.edit_count,
                    file.session_count,
                    file.repeated_read_sessions
                );
            }
        }
        if !self.known_blockers.is_empty() {
            let _ = writeln!(out, "\nKnown blockers:");
            for blocker in &self.known_blockers {
                let _ = writeln!(
                    out,
                    "- {} ({} occurrence(s), {} session(s)): {}",
                    blocker.signature, blocker.occurrences, blocker.session_count, blocker.sample
                );
            }
        }
        if !self.unresolved_work.is_empty() {
            let _ = writeln!(out, "\nUnresolved work:");
            for item in &self.unresolved_work {
                let _ = writeln!(out, "- {}", item);
            }
        }
        if !self.recent_changes.is_empty() {
            let _ = writeln!(out, "\nRecent changes:");
            for change in &self.recent_changes {
                let _ = writeln!(out, "- {}", change.summary);
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffActionItem {
    pub summary: String,
    pub file: Option<String>,
    pub confirmed: bool,
    pub evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffFileRef {
    pub path: String,
    pub exists_on_disk: Option<bool>,
    pub modified_since_last_session: Option<bool>,
    pub read_count: i64,
    pub edit_count: i64,
    pub evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectHandoff {
    pub budget: HandoffBudget,
    pub project_id: i64,
    pub project_name: String,
    pub generated_at: String,
    pub current_objective: String,
    pub implementation_state: String,
    pub changes_made: Vec<HandoffActionItem>,
    pub relevant_files: Vec<HandoffFileRef>,
    pub decisions_and_constraints: Vec<String>,
    pub commands_attempted: Vec<String>,
    pub verification_performed: Vec<String>,
    pub known_failures: Vec<String>,
    pub outstanding_work: Vec<String>,
    pub suggested_next_action: String,
    pub stale_warnings: Vec<String>,
    pub evidence_refs: Vec<String>,
    pub estimated_tokens: usize,
    pub markdown: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticItem {
    pub category: String,
    pub severity: String,
    pub title: String,
    pub summary: String,
    pub recommendation: String,
    pub evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticsReport {
    pub generated_at: String,
    pub project_id: Option<i64>,
    pub diagnostics: Vec<DiagnosticItem>,
    pub summary: String,
}

impl DiagnosticsReport {
    pub fn format_cli_report(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(out, "Palinex doctor - configuration diagnostics");
        let _ = writeln!(out, "Generated: {}", self.generated_at);
        if let Some(pid) = self.project_id {
            let _ = writeln!(out, "Project: #{}", pid);
        }
        let _ = writeln!(out, "Summary: {}", self.summary);
        if self.diagnostics.is_empty() {
            let _ = writeln!(out, "No configuration issues detected.");
        }
        for (idx, diag) in self.diagnostics.iter().enumerate() {
            let _ = writeln!(out, "\n[{}] {} ({})", idx + 1, diag.title, diag.severity);
            let _ = writeln!(out, "Category: {}", diag.category);
            let _ = writeln!(out, "Finding: {}", diag.summary);
            let _ = writeln!(out, "Recommendation: {}", diag.recommendation);
            if !diag.evidence_refs.is_empty() {
                let _ = writeln!(out, "Evidence: {}", diag.evidence_refs.join(", "));
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AbandonedWorkItem {
    pub project_id: i64,
    pub project_name: String,
    pub session_id: String,
    pub last_active_at: String,
    pub objective: String,
    pub observed_blockers: Vec<String>,
    pub repo_exists_on_disk: Option<bool>,
    pub suggested_restart_plan: String,
    pub evidence_refs: Vec<String>,
}

// ---------------------------------------------------------------------------
// Internal data structures
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ProjectRow {
    id: i64,
    name: String,
    root_path: String,
}

#[derive(Debug, Clone)]
struct SessionMeta {
    id: String,
    source_name: String,
    title: Option<String>,
    primary_model: Option<String>,
    started_at: Option<String>,
    ended_at: Option<String>,
    user_turns: i64,
    assistant_turns: i64,
    project_id: Option<i64>,
}

#[derive(Debug, Clone)]
struct EventRow {
    id: i64,
    session_id: String,
    seq: i64,
    timestamp: Option<String>,
    role: String,
    event_type: String,
    model: Option<String>,
    /// Shared with the tool uses, because all texts together are large.
    content: Rc<str>,
    tool_name: Option<String>,
    is_error: bool,
}

#[derive(Debug, Clone)]
struct EventMeta {
    provenance: String,
    intent: String,
    is_duplicate: bool,
}

#[derive(Debug, Clone)]
struct ToolUseInfo {
    session_id: String,
    event_id: i64,
    seq: i64,
    timestamp: Option<String>,
    tool_name: String,
    content: Rc<str>,
    file_display: Option<String>,
    file_key: Option<String>,
    command: Option<String>,
    is_read: bool,
    is_edit: bool,
    is_shell: bool,
    is_error: bool,
    result_event_id: Option<i64>,
    result_content: Option<Rc<str>>,
}

#[derive(Debug, Clone)]
struct TaskRow {
    id: i64,
    title: String,
    objective: String,
    status: String,
    outcome: String,
    requirements: Vec<String>,
    session_id: Option<String>,
    updated_at: String,
}

#[derive(Debug, Clone)]
struct ProjectAnalysis {
    project: ProjectRow,
    last_active_at: Option<String>,
    session_count: i64,
    active_sources: Vec<String>,
    active_models: Vec<String>,
    last_objective: Option<String>,
    last_session_id: Option<String>,
    recent_changes: Vec<EvidenceItem>,
    verified_commands: Vec<VerifiedCommand>,
    central_files: Vec<FileHotspot>,
    known_blockers: Vec<RecurringBlocker>,
    unresolved_work: Vec<String>,
    existing_instruction_files: Vec<String>,
    changes_made: Vec<HandoffActionItem>,
    decisions_and_constraints: Vec<String>,
    commands_attempted: Vec<String>,
    verification_performed: Vec<String>,
    known_failures: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommandOutcome {
    ConfirmedSuccess,
    ConfirmedFailure,
    OutcomeUnavailable,
}

#[derive(Default)]
struct CommandAgg {
    display: String,
    success: usize,
    failure: usize,
    unconfirmed: usize,
    sessions: BTreeSet<String>,
    event_ids: Vec<i64>,
    last_ts: Option<String>,
}

#[derive(Default)]
struct FileAgg {
    display: String,
    read_count: i64,
    edit_count: i64,
    sessions: BTreeSet<String>,
    read_by_session: BTreeMap<String, i64>,
    event_ids: Vec<i64>,
    last_ts: Option<String>,
}

#[derive(Default)]
struct BlockerAgg {
    signature: String,
    sample: String,
    occurrences: i64,
    sessions: BTreeSet<String>,
    event_ids: Vec<i64>,
    last_seen: Option<String>,
}

#[derive(Default)]
struct DecisionAgg {
    display: String,
    latest_ts: Option<String>,
    count: usize,
    is_constraint: bool,
}

#[derive(Default)]
struct DiagFileReadAgg {
    display: String,
    read_sessions: BTreeSet<String>,
    edited_sessions: BTreeSet<String>,
    read_by_session: BTreeMap<String, i64>,
    event_ids: Vec<i64>,
}

#[derive(Default)]
struct SetupFailureAgg {
    occurrences: i64,
    sessions: BTreeSet<String>,
    projects: BTreeSet<i64>,
    event_ids: Vec<i64>,
    sample: String,
}

#[derive(Default)]
struct FrictionCommandAgg {
    display: String,
    success: i64,
    failure: i64,
    sessions: BTreeSet<String>,
    event_ids: Vec<i64>,
}

#[derive(Default)]
struct BudgetDiagAgg {
    run_ids: BTreeSet<i64>,
    truncated_result_ids: Vec<i64>,
    evaluated: i64,
    truncated: i64,
    scheduled: i64,
}

#[derive(Default)]
struct RunResultAgg {
    total: i64,
    evaluated: i64,
    truncated: i64,
    truncated_ids: Vec<i64>,
}

struct BudgetCaps {
    max_tokens: usize,
    max_chars: usize,
    objective_chars: usize,
    state_chars: usize,
    item_chars: usize,
    command_chars: usize,
    path_chars: usize,
    changes: usize,
    files: usize,
    decisions: usize,
    commands: usize,
    verification: usize,
    failures: usize,
    outstanding: usize,
    suggested_chars: usize,
    evidence_refs: usize,
    stale_warnings: usize,
    recent_changes: usize,
}

fn caps_for(budget: HandoffBudget) -> BudgetCaps {
    match budget {
        HandoffBudget::Compact => BudgetCaps {
            max_tokens: budget.max_tokens(),
            max_chars: budget.max_chars(),
            objective_chars: 160,
            state_chars: 150,
            item_chars: 140,
            command_chars: 140,
            path_chars: 140,
            changes: 2,
            files: 2,
            decisions: 1,
            commands: 1,
            verification: 1,
            failures: 1,
            outstanding: 1,
            suggested_chars: 150,
            evidence_refs: 6,
            stale_warnings: 1,
            recent_changes: 0,
        },
        HandoffBudget::Standard => BudgetCaps {
            max_tokens: budget.max_tokens(),
            max_chars: budget.max_chars(),
            objective_chars: 280,
            state_chars: 260,
            item_chars: 240,
            command_chars: 240,
            path_chars: 240,
            changes: 4,
            files: 4,
            decisions: 3,
            commands: 3,
            verification: 2,
            failures: 2,
            outstanding: 2,
            suggested_chars: 260,
            evidence_refs: 8,
            stale_warnings: 2,
            recent_changes: 0,
        },
        HandoffBudget::Detailed => BudgetCaps {
            max_tokens: budget.max_tokens(),
            max_chars: budget.max_chars(),
            objective_chars: 480,
            state_chars: 420,
            item_chars: 340,
            command_chars: 320,
            path_chars: 320,
            changes: 6,
            files: 6,
            decisions: 5,
            commands: 5,
            verification: 4,
            failures: 4,
            outstanding: 4,
            suggested_chars: 420,
            evidence_refs: 20,
            stale_warnings: 4,
            recent_changes: 5,
        },
    }
}

// ---------------------------------------------------------------------------
// Small shared helpers
// ---------------------------------------------------------------------------

fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

fn parse_ts(raw: &str) -> Option<DateTime<Utc>> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S") {
        return Some(naive.and_utc());
    }
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S") {
        return Some(naive.and_utc());
    }
    if let Ok(date) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        if let Some(naive) = date.and_hms_opt(0, 0, 0) {
            return Some(naive.and_utc());
        }
    }
    None
}

fn ts_sort_key(ts: Option<&str>) -> i64 {
    ts.and_then(parse_ts)
        .map(|d| d.timestamp())
        .unwrap_or(i64::MIN)
}

fn update_max_ts(target: &mut Option<String>, candidate: Option<&str>) {
    let Some(c) = candidate.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    match target.as_deref() {
        None => *target = Some(c.to_string()),
        Some(current) => {
            let replace = match (parse_ts(current), parse_ts(c)) {
                (Some(a), Some(b)) => b > a,
                _ => c > current,
            };
            if replace {
                *target = Some(c.to_string());
            }
        }
    }
}

/// Truncate a prose string to `max_chars` characters. When truncation is
/// needed the cut always lands on the last whitespace boundary before the
/// limit (never inside a word) and `...` is appended. Text without any
/// whitespace before the limit (a single long token) is cut at the limit.
fn truncate_chars(text: &str, max_chars: usize) -> String {
    const ELLIPSIS: &str = "...";
    let ellipsis_len = ELLIPSIS.chars().count();
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    if max_chars <= ellipsis_len {
        return text.chars().take(max_chars).collect();
    }
    let head: String = text.chars().take(max_chars - ellipsis_len).collect();
    let head = match head.rfind(char::is_whitespace) {
        Some(idx) => {
            let candidate = head[..idx].trim_end();
            if candidate.is_empty() {
                head
            } else {
                candidate.to_string()
            }
        }
        None => head,
    };
    let mut out = head;
    out.push_str(ELLIPSIS);
    out
}

/// Truncate a file path to `max_chars` characters, cutting at the last path
/// component boundary so a file name is never chopped mid-name. `...` is
/// appended after the cut.
fn truncate_path(path: &str, max_chars: usize) -> String {
    const ELLIPSIS: &str = "...";
    let ellipsis_len = ELLIPSIS.chars().count();
    if path.chars().count() <= max_chars {
        return path.to_string();
    }
    if max_chars <= ellipsis_len {
        return path.chars().take(max_chars).collect();
    }
    let head: String = path.chars().take(max_chars - ellipsis_len).collect();
    let cut = match head.rfind(['/', '\\']) {
        Some(idx) if idx > 0 => idx,
        _ => head.chars().count(),
    };
    let mut out: String = head.chars().take(cut).collect();
    out.push_str(ELLIPSIS);
    out
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn decode_html_entities(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

/// Remove a paired wrapper block such as `<system-reminder>...</system-reminder>`
/// case-insensitively. An unclosed block is dropped through its opening tag.
fn strip_tag_block_ci(input: &str, open_prefix: &str, close_tag: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(start) = lower.find(open_prefix) else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        let lower_after = &lower[start..];
        let Some(gt_rel) = lower_after.find('>') else {
            break;
        };
        let content_start = start + gt_rel + 1;
        let search_lower = rest[content_start..].to_ascii_lowercase();
        if let Some(close_rel) = search_lower.find(close_tag) {
            let end = content_start + close_rel + close_tag.len();
            rest = &rest[end..];
        } else {
            rest = &rest[content_start..];
        }
    }
    out
}

fn strip_prompt_file_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < text.len() {
        if text.as_bytes()[i] == b'<' {
            let rest_lower = text[i..].to_ascii_lowercase();
            let is_close = rest_lower.starts_with("</file>") || rest_lower.starts_with("</file ");
            let is_open = rest_lower.starts_with("<file ")
                || rest_lower.starts_with("<file>")
                || rest_lower.starts_with("<file\t")
                || rest_lower.starts_with("<file\n");
            if is_close || is_open {
                if let Some(rel_end) = rest_lower.find('>') {
                    i += rel_end + 1;
                    continue;
                }
            }
        }
        let ch = text[i..].chars().next().unwrap_or_default();
        if ch == '\0' {
            break;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Strip prompt wrapper markup and decode common HTML entities from
/// user-derived objective text before it is displayed or redacted.
fn clean_user_text(raw: &str) -> String {
    let without_reminders = strip_tag_block_ci(raw, "<system-reminder", "</system-reminder>");
    let without_env = strip_tag_block_ci(
        &without_reminders,
        "<environment_context",
        "</environment_context>",
    );
    let without_file_tags = strip_prompt_file_tags(&without_env);
    collapse_whitespace(&decode_html_entities(&without_file_tags))
}

fn is_trivial_meta_directive(text: &str) -> bool {
    let normalized = collapse_whitespace(text)
        .trim_matches(|c: char| matches!(c, '.' | '!' | '?' | ',' | ':' | ';'))
        .to_ascii_lowercase();
    if normalized.is_empty() {
        return true;
    }
    if normalized.starts_with("reply with exactly")
        || normalized.starts_with("respond with exactly")
        || normalized.starts_with("answer with exactly")
        || normalized.starts_with("output with exactly")
    {
        return true;
    }
    if normalized.starts_with("okay do the checks")
        || normalized.starts_with("ok do the checks")
        || normalized == "do the checks"
    {
        return true;
    }
    if matches!(
        normalized.as_str(),
        "do not commit"
            | "don't commit"
            | "do not commit or push"
            | "don't commit or push"
            | "do not push"
            | "don't push"
            | "just analyze"
            | "just analyse"
            | "just analyze this"
            | "just analyze the code"
            | "only analyze"
            | "only analyse"
    ) {
        return true;
    }
    (normalized.starts_with("just analyze") || normalized.starts_with("just analyse"))
        && normalized.chars().count() <= 40
}

/// Tool errors sometimes arrive as JSON envelopes such as
/// `{"message":"Could not find oldString","type":"tool.execution"}`. Show
/// only the human-readable `message` field.
fn clean_tool_error_message(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if let Some(message) = value
                .get("message")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return message.to_string();
            }
            if let Some(message) = value
                .get("error")
                .and_then(|v| v.get("message"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return message.to_string();
            }
        }
    }
    trimmed.to_string()
}

fn to_repo_relative_path(raw: &str, root_path: &str) -> String {
    let mut normalized = crate::wsl::like_root(&raw.trim().replace('\\', "/"), root_path);
    if let Some(rest) = normalized.strip_prefix("//?/") {
        normalized = rest.to_string();
    }
    let root_norm = root_path.trim().replace('\\', "/");
    let root_norm = root_norm.strip_prefix("//?/").unwrap_or(&root_norm);
    let root_trim = root_norm.trim_end_matches('/');
    if root_trim.is_empty() {
        return normalized.trim_start_matches("./").to_string();
    }
    let lower = normalized.to_ascii_lowercase();
    let root_lower = root_trim.to_ascii_lowercase();
    if lower == root_lower {
        return ".".to_string();
    }
    let prefix = format!("{root_lower}/");
    if lower.starts_with(&prefix) {
        let rel: String = normalized
            .chars()
            .skip(root_trim.chars().count() + 1)
            .collect();
        return rel.trim_start_matches("./").to_string();
    }
    normalized.trim_start_matches("./").to_string()
}

/// Rewrite absolute paths under `root_path` (either slash style) to readable
/// repo-relative paths with `/` separators while preserving surrounding text.
fn normalize_repo_paths_in_text(text: &str, root_path: &str) -> String {
    let root_norm = root_path.trim().replace('\\', "/");
    let root_norm = root_norm.strip_prefix("//?/").unwrap_or(&root_norm);
    let root_trim = root_norm.trim_end_matches('/');
    if root_trim.is_empty() || text.is_empty() {
        return text.to_string();
    }
    // An agent in WSL writes the project folder as a Linux path.
    let linux = crate::wsl::linux_path(root_trim).filter(|linux| text.contains(linux.as_str()));
    let text = &match linux {
        Some(linux) => normalize_repo_paths_in_text(text, &linux),
        None => text.to_string(),
    };
    let root_slash = root_trim.to_ascii_lowercase();
    let root_backslash = root_slash.replace('/', "\\");
    let lower = text.to_ascii_lowercase();
    let root_len = root_trim.len();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < text.len() {
        let rest_lower = &lower[i..];
        let matched = if rest_lower.starts_with(&root_slash) {
            true
        } else {
            rest_lower.starts_with(&root_backslash)
        };
        if matched {
            let after = i + root_len;
            let prev_ok = i == 0 || {
                let prev = text[..i].chars().next_back().unwrap_or(' ');
                !(prev.is_ascii_alphanumeric() || matches!(prev, '_' | '-' | '.'))
            };
            let next_char = text[after..].chars().next();
            let after_ok = match next_char {
                None => true,
                Some(c) => {
                    c == '/'
                        || c == '\\'
                        || c.is_whitespace()
                        || matches!(
                            c,
                            '"' | '\'' | '`' | ')' | ']' | '}' | ',' | ';' | ':' | '.'
                        )
                }
            };
            if prev_ok && after_ok {
                let mut cursor = after;
                if text[cursor..].starts_with('/') || text[cursor..].starts_with('\\') {
                    cursor += 1;
                }
                let token_start = cursor;
                while cursor < text.len() {
                    let c = text[cursor..].chars().next().unwrap_or(' ');
                    if c.is_whitespace()
                        || matches!(
                            c,
                            '"' | '\'' | '`' | '<' | '>' | '|' | ';' | ',' | ')' | ']' | '}'
                        )
                    {
                        break;
                    }
                    cursor += c.len_utf8();
                }
                let token = text[token_start..cursor].replace('\\', "/");
                if token.is_empty() {
                    out.push('.');
                } else {
                    out.push_str(&token);
                }
                i = cursor;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap_or_default();
        if ch == '\0' {
            break;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn path_placeholder(index: usize) -> String {
    format!("\u{E000}PALINEXPATH{index}\u{E001}")
}

/// Mask local absolute paths and git remotes so the generic redactor does not
/// rewrite or mangle them. Secrets, emails and credentials are left in place
/// for the redactor to handle.
fn mask_local_paths(text: &str) -> (String, Vec<String>) {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut originals: Vec<String> = Vec::new();
    let mut i = 0usize;
    let unix_prefixes = [
        "/users/",
        "/home/",
        "/root/",
        "/var/",
        "/tmp/",
        "/opt/",
        "/etc/",
        "/mnt/",
        "/private/",
        "/volumes/",
        "/workspace/",
        "/srv/",
    ];
    let is_delimiter = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '`' | '<' | '>' | '|' | ';' | ',' | ')' | ']' | '}'
            )
    };
    while i < text.len() {
        let b = bytes[i];
        let prev = text[..i].chars().next_back().unwrap_or(' ');
        let boundary = i == 0 || !(prev.is_ascii_alphanumeric() || matches!(prev, '_' | '-' | '.'));
        let mut_end = |start: usize, include_extra: bool| -> usize {
            let mut end = start;
            while end < text.len() {
                let c = text[end..].chars().next().unwrap_or(' ');
                if is_delimiter(c) || (include_extra && matches!(c, '(' | '[')) {
                    break;
                }
                end += c.len_utf8();
            }
            end
        };
        let mut matched_len: Option<usize> = None;
        if boundary
            && b.is_ascii_alphabetic()
            && i + 2 < bytes.len()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
        {
            let end = mut_end(i + 3, false);
            matched_len = Some(end - i);
        } else if boundary && b == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
            let end = mut_end(i + 2, false);
            if end > i + 4 {
                matched_len = Some(end - i);
            }
        } else if boundary
            && b == b'~'
            && i + 1 < bytes.len()
            && (bytes[i + 1] == b'/' || bytes[i + 1] == b'\\')
        {
            let end = mut_end(i + 2, false);
            matched_len = Some(end - i);
        } else if boundary && b == b'/' {
            let rest_lower = &lower[i..];
            if unix_prefixes.iter().any(|p| rest_lower.starts_with(p)) {
                let end = mut_end(i + 1, false);
                matched_len = Some(end - i);
            }
        } else if boundary && lower[i..].starts_with("git@") {
            let end = mut_end(i + 4, true);
            if end > i + 4 {
                matched_len = Some(end - i);
            }
        }
        if let Some(len) = matched_len {
            let original = text[i..i + len].to_string();
            let index = originals.len();
            out.push_str(&path_placeholder(index));
            originals.push(original);
            i += len;
            continue;
        }
        let ch = text[i..].chars().next().unwrap_or_default();
        if ch == '\0' {
            break;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, originals)
}

/// Local-safe redaction for offline status, resume, intelligence, diagnostics
/// and handoff views. Secrets, API keys, tokens, credentials and emails remain
/// strictly redacted, while local paths under the project root are rewritten
/// to readable repo-relative paths and other local paths stay readable.
struct LocalRedactor {
    inner: Redactor,
    root_path: String,
}

impl LocalRedactor {
    fn new(root_path: &str) -> Self {
        let policy = RedactionPolicy {
            sensitive_terms: Vec::new(),
            redact_all_urls: true,
            allow_high_risk_submission: false,
        };
        Self {
            inner: Redactor::new(policy),
            root_path: root_path.to_string(),
        }
    }

    fn redact(&mut self, text: &str) -> String {
        let normalized = normalize_repo_paths_in_text(text, &self.root_path);
        let (masked, originals) = mask_local_paths(&normalized);
        let mut redacted = self.inner.redact(&masked);
        for (index, original) in originals.into_iter().enumerate() {
            redacted = redacted.replace(&path_placeholder(index), &original);
        }
        redacted
    }
}

fn push_unique(vec: &mut Vec<String>, value: String) {
    if !value.is_empty() && !vec.iter().any(|v| v == &value) {
        vec.push(value);
    }
}

fn join_or_none(items: &[String]) -> String {
    if items.is_empty() {
        "none".to_string()
    } else {
        items.join(", ")
    }
}

fn build_refs(event_ids: &[i64], sessions: &BTreeSet<String>, limit: usize) -> Vec<String> {
    let mut refs: Vec<String> = Vec::new();
    for id in event_ids {
        if refs.len() >= limit {
            break;
        }
        let r = format!("event:{id}");
        if !refs.contains(&r) {
            refs.push(r);
        }
    }
    for sid in sessions {
        if refs.len() >= limit {
            break;
        }
        let r = format!("session:{sid}");
        if !refs.contains(&r) {
            refs.push(r);
        }
    }
    refs
}

fn normalize_path_for_match(raw: &str) -> String {
    let mut s = raw.trim().to_string();
    if let Some(rest) = s.strip_prefix("\\\\?\\") {
        s = rest.to_string();
    }
    if let Some(rest) = s.strip_prefix("//?/") {
        s = rest.to_string();
    }
    s = s
        .replace('\\', "/")
        .replacen("//wsl$/", "//wsl.localhost/", 1);
    while s.contains("//") {
        s = s.replace("//", "/");
    }
    while s.len() > 1 && s.ends_with('/') {
        if s.len() == 3 && s.as_bytes().get(1) == Some(&b':') {
            break;
        }
        s.pop();
    }
    if cfg!(windows) {
        s = s.to_lowercase();
    }
    s
}

fn path_prefix_match(candidate: &str, cwd: &str) -> bool {
    if candidate.is_empty() || cwd.is_empty() {
        return false;
    }
    if candidate == cwd {
        return true;
    }
    if candidate == "/" || candidate.ends_with(":/") {
        return cwd.starts_with(candidate);
    }
    cwd.starts_with(candidate) && cwd.as_bytes().get(candidate.len()) == Some(&b'/')
}

fn table_columns_set(conn: &Connection, table: &str) -> Result<BTreeSet<String>> {
    if !crate::adapters::table_exists(conn, table)? {
        return Ok(BTreeSet::new());
    }
    let cols = crate::adapters::table_columns(conn, table)?;
    Ok(cols.into_iter().collect())
}

fn canonical_project_id(conn: &Connection, project_id: i64) -> Result<i64> {
    if crate::adapters::table_exists(conn, "project_identity")? {
        let mapped: Option<i64> = conn
            .query_row(
                "SELECT canonical_project_id FROM project_identity WHERE project_id = ?1",
                params![project_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(cid) = mapped {
            return Ok(cid);
        }
    }
    Ok(project_id)
}

fn project_scope_clause(alias: &str, has_identity: bool) -> String {
    if has_identity {
        format!(
            "({alias}.project_id = ?1 OR {alias}.project_id IN (SELECT project_id FROM project_identity WHERE canonical_project_id = ?1))"
        )
    } else {
        format!("{alias}.project_id = ?1")
    }
}

fn optional_scope_clause(alias: &str, has_identity: bool) -> String {
    if has_identity {
        format!(
            "(?1 IS NULL OR {alias}.project_id = ?1 OR {alias}.project_id IN (SELECT project_id FROM project_identity WHERE canonical_project_id = ?1))"
        )
    } else {
        format!("(?1 IS NULL OR {alias}.project_id = ?1)")
    }
}

fn load_project(conn: &Connection, project_id: i64) -> Result<Option<ProjectRow>> {
    let canonical = canonical_project_id(conn, project_id)?;
    let load = |pid: i64| -> Result<Option<ProjectRow>> {
        let row = conn
            .query_row(
                "SELECT id, name, root_path FROM projects WHERE id = ?1",
                params![pid],
                |r| {
                    Ok(ProjectRow {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        root_path: r.get(2)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    };
    if let Some(row) = load(canonical)? {
        return Ok(Some(row));
    }
    if canonical != project_id {
        return load(project_id);
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// Tool argument parsing and classification
// ---------------------------------------------------------------------------

fn parse_json(content: &str) -> Option<serde_json::Value> {
    serde_json::from_str::<serde_json::Value>(content.trim()).ok()
}

fn value_string(v: &serde_json::Value, keys: &[&str]) -> Option<String> {
    let obj = v.as_object()?;
    for key in keys {
        if let Some(val) = obj.get(*key) {
            if let Some(s) = val.as_str() {
                if !s.trim().is_empty() {
                    return Some(s.trim().to_string());
                }
            }
        }
    }
    None
}

fn extract_file_path(content: &str, project_root: &str) -> Option<(String, String)> {
    let raw = if let Some(v) = parse_json(content) {
        value_string(
            &v,
            &[
                "file_path",
                "filePath",
                "path",
                "file",
                "filename",
                "target_file",
                "absolute_path",
            ],
        )?
    } else {
        let first_line = content.lines().next().unwrap_or("").trim();
        if first_line.is_empty()
            || first_line.chars().count() > 500
            || first_line.contains(char::is_whitespace)
        {
            return None;
        }
        first_line.to_string()
    };
    let display = to_repo_relative_path(&raw, project_root);
    if display.is_empty() || display == "." {
        return None;
    }
    let key = display.to_ascii_lowercase();
    Some((display, key))
}

fn extract_command(content: &str) -> Option<String> {
    if let Some(v) = parse_json(content) {
        if let Some(cmd) = value_string(
            &v,
            &["command", "cmd", "script", "command_line", "shell_command"],
        ) {
            return Some(cmd);
        }
        if let Some(arr) = v.get("args").and_then(|a| a.as_array()) {
            let joined = arr
                .iter()
                .filter_map(|x| x.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            if !joined.trim().is_empty() {
                return Some(joined);
            }
        }
        if let Some(args) = v.get("args").and_then(|a| a.as_str()) {
            if !args.trim().is_empty() {
                return Some(args.to_string());
            }
        }
        return None;
    }
    let first_line = content.lines().next().unwrap_or("").trim();
    if first_line.is_empty() || first_line.chars().count() > 500 {
        return None;
    }
    Some(first_line.to_string())
}

fn is_read_tool(tool: &str) -> bool {
    let t = tool.to_ascii_lowercase();
    t.contains("read")
        || t.contains("view_file")
        || t.contains("open_file")
        || t == "cat"
        || t == "view"
        || t == "get_file"
}

fn is_edit_tool(tool: &str) -> bool {
    let t = tool.to_ascii_lowercase();
    t.contains("edit")
        || t.contains("write")
        || t.contains("patch")
        || t.contains("replace")
        || t.contains("create_file")
        || t.contains("apply_patch")
        || t == "notebookedit"
}

fn is_shell_tool(tool: &str) -> bool {
    let t = tool.to_ascii_lowercase();
    t.contains("bash")
        || t.contains("shell")
        || t.contains("exec")
        || t.contains("terminal")
        || t.contains("command")
        || t.contains("powershell")
}

/// Classify a shell invocation from the evidence actually recorded for it.
/// Only an observed, non-error tool result counts as a confirmed success.
fn command_outcome(tu: &ToolUseInfo) -> CommandOutcome {
    if tu.is_error {
        return CommandOutcome::ConfirmedFailure;
    }
    if tu.result_event_id.is_some() {
        if tu
            .result_content
            .as_deref()
            .is_some_and(shell_result_indicates_failure)
        {
            return CommandOutcome::ConfirmedFailure;
        }
        return CommandOutcome::ConfirmedSuccess;
    }
    CommandOutcome::OutcomeUnavailable
}

/// Detect explicit non-zero exit or failure markers in a non-error shell result.
fn shell_result_indicates_failure(content: &str) -> bool {
    let lower = content.to_ascii_lowercase();
    if lower.contains("non-zero exit") || lower.contains("nonzero exit") {
        return true;
    }
    for marker in ["exit code", "exited with code", "exit_code", "exitcode"] {
        let mut rest = lower.as_str();
        while let Some(pos) = rest.find(marker) {
            let tail = rest[pos + marker.len()..].trim_start_matches([' ', '=', ':']);
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            if matches!(digits.parse::<i32>(), Ok(code) if code != 0) {
                return true;
            }
            rest = &rest[pos + marker.len()..];
        }
    }
    false
}

fn is_verification_command(cmd: &str) -> bool {
    let lower = cmd.to_ascii_lowercase();
    let needles = [
        "cargo test",
        "cargo build",
        "cargo check",
        "cargo clippy",
        "cargo fmt",
        "pytest",
        "py.test",
        "python -m pytest",
        "python3 -m pytest",
        "unittest",
        "npm test",
        "npm run test",
        "npm run build",
        "npm run lint",
        "npm run typecheck",
        "npm run type-check",
        "pnpm test",
        "pnpm build",
        "pnpm lint",
        "yarn test",
        "yarn build",
        "yarn lint",
        "bun test",
        "vitest",
        "jest",
        "mocha",
        "playwright test",
        "go test",
        "go build",
        "go vet",
        "mvn test",
        "mvn verify",
        "mvn package",
        "gradle test",
        "gradle build",
        "./gradlew test",
        "./gradlew build",
        "dotnet test",
        "dotnet build",
        "tsc",
        "eslint",
        "ruff check",
        "mypy",
        "make test",
        "make check",
        "make build",
        "cmake --build",
        "just test",
    ];
    needles.iter().any(|n| lower.contains(n))
}

pub(crate) fn shell_segments(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut chars = cmd.chars().peekable();
    let flush = |current: &mut String, out: &mut Vec<String>| {
        let trimmed = current.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
        current.clear();
    };
    while let Some(c) = chars.next() {
        match c {
            ';' | '\n' => flush(&mut current, &mut out),
            '&' => {
                if chars.peek() == Some(&'&') {
                    chars.next();
                    flush(&mut current, &mut out);
                } else {
                    current.push(c);
                }
            }
            '|' => {
                if chars.peek() == Some(&'|') {
                    chars.next();
                }
                flush(&mut current, &mut out);
            }
            _ => current.push(c),
        }
    }
    flush(&mut current, &mut out);
    out
}

pub(crate) fn strip_shell_wrappers(segment: &str) -> String {
    let mut s = segment.trim().trim_start_matches('(').trim().to_string();
    loop {
        let trimmed = s.trim().to_string();
        if trimmed.is_empty() {
            return String::new();
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let first = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("").trim_start();
        let first_lower = first.to_ascii_lowercase();
        if first_lower == "time" {
            if rest.is_empty() {
                return String::new();
            }
            s = rest.to_string();
            continue;
        }
        if first_lower == "timeout" {
            if rest.is_empty() {
                return String::new();
            }
            let mut p2 = rest.splitn(2, char::is_whitespace);
            let _duration = p2.next().unwrap_or("");
            let after = p2.next().unwrap_or("").trim_start();
            if after.is_empty() {
                return String::new();
            }
            s = after.to_string();
            continue;
        }
        if matches!(first_lower.as_str(), "sudo" | "env" | "command") {
            if rest.is_empty() {
                return String::new();
            }
            s = rest.to_string();
            continue;
        }
        if let Some((key, _)) = first.split_once('=') {
            let key_clean = key.strip_prefix("$env:").unwrap_or(key);
            if !key_clean.is_empty()
                && !key_clean.starts_with('-')
                && key_clean
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                if rest.is_empty() {
                    return String::new();
                }
                s = rest.to_string();
                continue;
            }
        }
        return trimmed;
    }
}

fn executable_name(cleaned: &str) -> String {
    let first = cleaned
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(|c| c == '"' || c == '\'');
    let lower = first.to_ascii_lowercase();
    let base = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
    base.trim_end_matches(".exe")
        .trim_end_matches(".cmd")
        .trim_end_matches(".bat")
        .to_string()
}

fn is_disallowed_shell_executable(exe: &str) -> bool {
    matches!(
        exe,
        "mkdir"
            | "md"
            | "mklink"
            | "sed"
            | "grep"
            | "egrep"
            | "fgrep"
            | "rg"
            | "ripgrep"
            | "cat"
            | "type"
            | "more"
            | "less"
            | "robocopy"
            | "xcopy"
            | "copy"
            | "cp"
            | "mv"
            | "move"
            | "rm"
            | "del"
            | "erase"
            | "rmdir"
            | "rd"
            | "taskkill"
            | "kill"
            | "pkill"
            | "echo"
            | "printf"
            | "ls"
            | "dir"
            | "find"
            | "findstr"
            | "touch"
            | "chmod"
            | "chown"
            | "tee"
            | "out-file"
            | "set-content"
            | "add-content"
            | "clear-content"
            | "write-output"
            | "write-host"
            | "get-childitem"
            | "gci"
            | "select-string"
            | "sls"
            | "awk"
            | "curl"
            | "wget"
            | "tar"
            | "unzip"
            | "zip"
            | "7z"
    )
}

pub(crate) fn is_verification_invocation_segment(cleaned: &str) -> bool {
    let lower = cleaned.to_ascii_lowercase();
    let tokens: Vec<&str> = lower.split_whitespace().collect();
    if tokens.is_empty() {
        return false;
    }
    let exe = executable_name(cleaned);
    let rest = if tokens.len() > 1 {
        &tokens[1..]
    } else {
        &tokens[0..0]
    };
    match exe.as_str() {
        "cargo" => rest.iter().any(|t| {
            matches!(
                *t,
                "test" | "nextest" | "check" | "clippy" | "build" | "fmt"
            )
        }),
        "pytest" | "py.test" | "jest" | "vitest" | "mocha" | "rspec" | "phpunit" | "ctest"
        | "tox" | "nox" | "mypy" | "eslint" | "tsc" | "unittest" | "ruff" => true,
        "npm" | "pnpm" | "yarn" | "bun" => {
            let cmd = rest
                .iter()
                .find(|t| !t.starts_with('-'))
                .copied()
                .unwrap_or("");
            if cmd == "run" || cmd == "exec" {
                let sub = rest
                    .iter()
                    .position(|t| *t == "run" || *t == "exec")
                    .and_then(|idx| rest.get(idx + 1).copied())
                    .unwrap_or("");
                matches!(sub, "test" | "build" | "lint" | "typecheck" | "type-check")
                    || sub.starts_with("test:")
                    || sub.starts_with("lint:")
                    || sub.starts_with("build:")
            } else {
                matches!(
                    cmd,
                    "test" | "t" | "build" | "lint" | "typecheck" | "type-check"
                ) || cmd.starts_with("test:")
                    || cmd.starts_with("lint:")
                    || cmd.starts_with("build:")
            }
        }
        "npx" | "bunx" => {
            let cmd = rest
                .iter()
                .find(|t| !t.starts_with('-'))
                .copied()
                .unwrap_or("");
            matches!(
                cmd,
                "jest"
                    | "vitest"
                    | "tsc"
                    | "eslint"
                    | "mocha"
                    | "playwright"
                    | "cypress"
                    | "nextest"
            )
        }
        "python" | "python3" | "py" => {
            rest.windows(2).any(|w| {
                w[0] == "-m" && matches!(w[1], "pytest" | "unittest" | "mypy" | "ruff" | "py.test")
            }) || rest
                .iter()
                .any(|t| t.ends_with("pytest") || t.ends_with("manage.py"))
        }
        "go" => rest
            .first()
            .map(|t| matches!(*t, "test" | "build" | "vet"))
            .unwrap_or(false),
        "mvn" | "mvnw" => rest
            .iter()
            .any(|t| matches!(*t, "test" | "verify" | "package" | "compile")),
        "gradle" | "gradlew" => rest
            .iter()
            .any(|t| matches!(*t, "test" | "build" | "check")),
        "dotnet" => rest
            .first()
            .map(|t| matches!(*t, "test" | "build"))
            .unwrap_or(false),
        "make" | "just" => rest
            .iter()
            .any(|t| matches!(*t, "test" | "check" | "build" | "verify")),
        "cmake" => rest
            .iter()
            .any(|t| *t == "--build" || matches!(*t, "test" | "build")),
        "playwright" => rest.first() == Some(&"test"),
        "cypress" => rest.first() == Some(&"run"),
        _ => false,
    }
}

fn is_verification_friction_command(cmd: &str) -> bool {
    let mut has_verification = false;
    for raw_segment in shell_segments(cmd) {
        let cleaned = strip_shell_wrappers(&raw_segment);
        if cleaned.is_empty() {
            continue;
        }
        let exe = executable_name(&cleaned);
        if exe.is_empty() {
            continue;
        }
        if matches!(
            exe.as_str(),
            "cd" | "pushd" | "popd" | "set-location" | "chdir"
        ) {
            continue;
        }
        if is_disallowed_shell_executable(&exe) {
            return false;
        }
        if is_verification_invocation_segment(&cleaned) {
            has_verification = true;
            continue;
        }
        if has_verification
            && matches!(
                exe.as_str(),
                "tail"
                    | "head"
                    | "wc"
                    | "sort"
                    | "uniq"
                    | "cut"
                    | "tr"
                    | "select-object"
                    | "format-table"
                    | "measure-object"
            )
        {
            continue;
        }
        return false;
    }
    has_verification
}

fn classify_error_signature(content: &str) -> String {
    let lower = content.to_ascii_lowercase();
    if lower.trim().is_empty() {
        return "Empty error result".to_string();
    }
    if lower.contains("user rejected")
        || lower.contains("tool use was rejected")
        || lower.contains("request interrupted")
        || lower.contains("operation was aborted")
    {
        return "User rejected or interrupted".to_string();
    }
    if lower.contains("command not found")
        || lower.contains("not recognized as the name")
        || lower.contains("is not recognized as an internal")
    {
        return "Command not found".to_string();
    }
    if lower.contains("permission denied")
        || lower.contains("eacces")
        || lower.contains("access is denied")
        || lower.contains("operation not permitted")
    {
        return "Permission denied".to_string();
    }
    if lower.contains("no module named")
        || lower.contains("modulenotfounderror")
        || lower.contains("cannot find module")
        || lower.contains("module not found")
        || lower.contains("missing dependency")
        || lower.contains("missing dependencies")
        || lower.contains("importerror")
        || lower.contains("could not resolve")
    {
        return "Missing module or dependency".to_string();
    }
    if lower.contains("string to replace not found")
        || lower.contains("string-not-found")
        || lower.contains("string not found")
        || lower.contains("old_string")
        || lower.contains("oldstring")
        || lower.contains("no changes made")
        || lower.contains("edit failed")
        || lower.contains("multiple matches")
        || lower.contains("matches of the string")
        || lower.contains("target snippet not found")
    {
        return "Edit mismatch / string not found".to_string();
    }
    if lower.contains("traceback (most recent call last)")
        && !lower.contains("filenotfounderror")
        && !lower.contains("assertionerror")
        && !lower.contains("syntaxerror")
        && !lower.contains("timeout")
    {
        return "Runtime exception".to_string();
    }
    if lower.contains("file not found")
        || lower.contains("no such file")
        || lower.contains("enoent")
        || lower.contains("cannot find the file")
        || lower.contains("does not exist")
    {
        return "File not found (ENOENT)".to_string();
    }
    if lower.contains("assertionerror")
        || lower.contains("assertion failed")
        || lower.contains("tests failed")
        || lower.contains("failed tests")
        || lower.contains("test failed")
        || lower.contains("failures =")
        || lower.contains("not ok ")
    {
        return "Test failure".to_string();
    }
    if lower.contains("syntaxerror")
        || lower.contains("unexpected token")
        || lower.contains("expected expression")
        || lower.contains("cannot find name")
        || lower.contains("not assignable")
        || lower.contains("compile error")
        || lower.contains("compilation failed")
        || lower.contains("build failed")
        || lower.contains("could not compile")
        || lower.contains("error[e")
    {
        return "Compilation failure".to_string();
    }
    if lower.contains("timeout")
        || lower.contains("timed out")
        || lower.contains("etimedout")
        || lower.contains("deadline exceeded")
    {
        return "Timeout".to_string();
    }
    if lower.contains("connection refused")
        || lower.contains("econnrefused")
        || lower.contains("network error")
        || lower.contains("enotfound")
        || lower.contains("getaddrinfo")
        || lower.contains("certificate")
    {
        return "Network failure".to_string();
    }
    if lower.contains("merge conflict")
        || lower.contains("diverging branches")
        || lower.contains("not a git")
    {
        return "Git error".to_string();
    }
    if (lower.contains("json") && (lower.contains("parse") || lower.contains("decode")))
        || lower.contains("unexpected end of json")
        || lower.contains("invalid json")
    {
        return "JSON parse error".to_string();
    }
    if lower.contains("traceback (most recent call last)") {
        return "Runtime exception".to_string();
    }
    if lower.contains("command exited with code")
        || lower.contains("exit code ")
        || lower.contains("exited with code")
        || lower.contains("returned non-zero")
        || lower.contains("non-zero exit")
    {
        return "Non-zero exit status".to_string();
    }
    if lower.contains("error")
        || lower.contains("exception")
        || lower.contains("failed")
        || lower.contains("failure")
    {
        return "Other tool error".to_string();
    }
    "Tool error".to_string()
}

/// `ls`, `cat` and similar reporting a path that is not there. The agent was
/// looking around; nothing is wrong with the setup.
fn is_lookup_miss(lower: &str) -> bool {
    [
        "ls:", "cat:", "head:", "tail:", "grep:", "sed:", "find:", "wc:", "cd:", "cp:", "stat:",
    ]
    .iter()
    .any(|tool| lower.contains(tool))
}

fn setup_failure_signature(content: &str) -> Option<&'static str> {
    let lower = content.to_ascii_lowercase();
    if lower.contains("command not found")
        || lower.contains("not recognized as the name")
        || lower.contains("is not recognized as an internal")
    {
        Some("command not found")
    } else if lower.contains("no module named")
        || lower.contains("modulenotfounderror")
        || lower.contains("cannot find module")
        || lower.contains("missing dependency")
        || lower.contains("missing dependencies")
    {
        Some("No module named / missing dependency")
    } else if lower.contains("enoent")
        || (lower.contains("no such file or directory") && !is_lookup_miss(&lower))
    {
        Some("ENOENT")
    } else if lower.contains("permission denied")
        || lower.contains("eacces")
        || lower.contains("access is denied")
    {
        Some("permission denied")
    } else {
        None
    }
}

pub(crate) fn is_edit_mismatch_content(content: &str) -> bool {
    let lower = content.to_ascii_lowercase();
    [
        "string to replace not found",
        "string-not-found",
        "string not found",
        "old_string",
        "oldstring",
        "no changes made",
        "edit failed",
        "multiple matches",
        "matches of the string",
        "target snippet not found",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn is_non_human_message(content: &str) -> bool {
    let lower = content.to_ascii_lowercase();
    crate::tasks::is_agent_injected(content)
        || lower.contains("<system-reminder>")
        || lower.contains("stop hook feedback")
        || lower.contains("<command-name>")
        || lower.contains("<command-message>")
        || lower.contains("<local-command")
        || lower.contains("<environment_context>")
        || lower.contains("agents.md instructions")
        || lower.contains("this session is being continued")
        || lower.contains("parent conversation id")
        || lower.contains("you are an explorer agent")
        || lower.contains("<diff-")
        || lower.contains("diff --git")
}

fn is_control_text(content: &str) -> bool {
    let norm = content
        .trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if norm.is_empty() {
        return true;
    }
    if norm.contains("[request interrupted") {
        return true;
    }
    if norm.contains("usage limit") && (norm.contains("continue") || norm.contains("resume")) {
        return true;
    }
    matches!(
        norm.as_str(),
        "yes"
            | "y"
            | "ok"
            | "okay"
            | "commit and push"
            | "update?"
            | "go ahead"
            | "proceed"
            | "continue"
            | "continue from where you left off"
            | "continue from where you left off."
            | "please continue"
            | "try again"
            | "retry"
    )
}

fn has_constraint_cue(lower: &str) -> bool {
    [
        "must",
        "do not",
        "don't",
        "never",
        "always",
        "only",
        "without",
        "constraint",
        "avoid",
        "keep ",
        "ensure",
        "instead",
        "no new",
        "prefer",
        "required",
        "should not",
        "preserve",
        "don't break",
        "no external",
        "use ",
    ]
    .iter()
    .any(|cue| lower.contains(cue))
}

fn is_assistant_proposal(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "i will",
        "i'll",
        "we will",
        "will update",
        "will add",
        "will fix",
        "will change",
        "plan to",
        "next step",
        "propose",
        "suggest",
        "should update",
        "could update",
        "intend to",
        "going to",
        "todo:",
        "let me update",
        "i would",
        "would update",
        "still need to",
        "needs to be updated",
        "updated ",
        "edited ",
        "changed ",
        "added ",
        "fixed ",
        "implemented ",
        "refactored ",
        "created ",
        "removed ",
    ]
    .iter()
    .any(|cue| lower.contains(cue))
}

fn parse_string_list(raw: &str) -> Vec<String> {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(raw) {
        if let Some(arr) = v.as_array() {
            return arr
                .iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect();
        }
    }
    Vec::new()
}

fn check_instruction_files(root_path: &str) -> Vec<String> {
    let root = Path::new(root_path);
    if !crate::wsl::is_dir(root) {
        return Vec::new();
    }
    let candidates = [
        "AGENTS.md",
        "CLAUDE.md",
        "README.md",
        ".cursorrules",
        ".clinerules",
        ".windsurfrules",
        "GEMINI.md",
        "CONTRIBUTING.md",
        "copilot-instructions.md",
    ];
    let mut out = Vec::new();
    for candidate in candidates {
        if root.join(candidate).is_file() {
            out.push(candidate.to_string());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Event loading helpers
// ---------------------------------------------------------------------------

fn build_tool_uses(
    events_by_session: &BTreeMap<String, Vec<EventRow>>,
    project_root: &str,
    tc_errors: &BTreeMap<(String, i64), i64>,
) -> Vec<ToolUseInfo> {
    let mut out: Vec<ToolUseInfo> = Vec::new();
    for (session_id, events) in events_by_session {
        let mut pending: Vec<usize> = Vec::new();
        for ev in events {
            if ev.event_type == "tool_use" {
                let tool_name = ev.tool_name.clone().unwrap_or_default();
                let (file_display, file_key) = match extract_file_path(&ev.content, project_root) {
                    Some((d, k)) => (Some(d), Some(k)),
                    None => (None, None),
                };
                let command = extract_command(&ev.content).map(|c| collapse_whitespace(&c));
                let is_read = is_read_tool(&tool_name);
                let is_edit = is_edit_tool(&tool_name);
                let is_shell = is_shell_tool(&tool_name);
                let tc_error = tc_errors
                    .get(&(session_id.clone(), ev.seq))
                    .copied()
                    .unwrap_or(0)
                    != 0;
                out.push(ToolUseInfo {
                    session_id: session_id.clone(),
                    event_id: ev.id,
                    seq: ev.seq,
                    timestamp: ev.timestamp.clone(),
                    tool_name,
                    content: ev.content.clone(),
                    file_display,
                    file_key,
                    command,
                    is_read,
                    is_edit,
                    is_shell,
                    is_error: ev.is_error || tc_error,
                    result_event_id: None,
                    result_content: None,
                });
                pending.push(out.len() - 1);
            } else if ev.event_type == "tool_result" && !pending.is_empty() {
                let pos = if let Some(tn) = ev
                    .tool_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                {
                    pending
                        .iter()
                        .position(|&idx| out[idx].tool_name.eq_ignore_ascii_case(tn))
                        .unwrap_or(0)
                } else {
                    0
                };
                let idx = pending.remove(pos);
                out[idx].result_event_id = Some(ev.id);
                out[idx].result_content = Some(ev.content.clone());
                if ev.is_error {
                    out[idx].is_error = true;
                }
            }
        }
    }
    out
}

fn load_scoped_events(
    conn: &Connection,
    scope_pid: Option<i64>,
    has_identity: bool,
    event_types: &str,
) -> Result<BTreeMap<String, Vec<EventRow>>> {
    let scope = optional_scope_clause("s", has_identity);
    let sql = format!(
        "SELECT e.id, e.session_id, e.seq, e.timestamp, e.role, e.event_type, e.model,
                COALESCE(e.content,''), e.tool_name, COALESCE(e.is_error,0)
         FROM events e JOIN sessions s ON s.id = e.session_id
         WHERE {scope} AND e.event_type IN ({event_types})
         ORDER BY e.session_id ASC, e.seq ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![scope_pid], |r| {
        Ok(EventRow {
            id: r.get(0)?,
            session_id: r.get(1)?,
            seq: r.get(2)?,
            timestamp: r.get(3)?,
            role: r.get(4)?,
            event_type: r.get(5)?,
            model: r.get(6)?,
            content: r.get(7)?,
            tool_name: r.get(8)?,
            is_error: r.get::<_, i64>(9)? != 0,
        })
    })?;
    let mut map: BTreeMap<String, Vec<EventRow>> = BTreeMap::new();
    for row in rows {
        let ev = row?;
        map.entry(ev.session_id.clone()).or_default().push(ev);
    }
    Ok(map)
}

fn load_scoped_tc_errors(
    conn: &Connection,
    scope_pid: Option<i64>,
    has_identity: bool,
) -> Result<BTreeMap<(String, i64), i64>> {
    let scope = optional_scope_clause("s", has_identity);
    let sql = format!(
        "SELECT tc.session_id, tc.event_seq, COALESCE(tc.is_error,0)
         FROM tool_calls tc JOIN sessions s ON s.id = tc.session_id
         WHERE {scope}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![scope_pid], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    let mut map = BTreeMap::new();
    for row in rows {
        let (sid, seq, err) = row?;
        map.insert((sid, seq), err);
    }
    Ok(map)
}

fn load_scoped_event_meta(
    conn: &Connection,
    scope_pid: Option<i64>,
    has_identity: bool,
) -> Result<BTreeMap<i64, EventMeta>> {
    if !crate::adapters::table_exists(conn, "event_metadata")? {
        return Ok(BTreeMap::new());
    }
    let scope = optional_scope_clause("s", has_identity);
    let sql = format!(
        "SELECT em.event_id, COALESCE(em.provenance,''), COALESCE(em.interaction_intent,''),
                COALESCE(em.is_duplicate,0)
         FROM event_metadata em JOIN sessions s ON s.id = em.session_id
         WHERE {scope}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![scope_pid], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
        ))
    })?;
    let mut map = BTreeMap::new();
    for row in rows {
        let (id, provenance, intent, dup) = row?;
        map.insert(
            id,
            EventMeta {
                provenance,
                intent,
                is_duplicate: dup != 0,
            },
        );
    }
    Ok(map)
}

fn load_scoped_interruptions(
    conn: &Connection,
    scope_pid: Option<i64>,
    has_identity: bool,
) -> Result<BTreeMap<String, i64>> {
    if !crate::adapters::table_exists(conn, "session_intervention_metrics")? {
        return Ok(BTreeMap::new());
    }
    let scope = optional_scope_clause("s", has_identity);
    let sql = format!(
        "SELECT m.session_id, COALESCE(m.interruptions,0)
         FROM session_intervention_metrics m JOIN sessions s ON s.id = m.session_id
         WHERE {scope}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![scope_pid], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })?;
    let mut map = BTreeMap::new();
    for row in rows {
        let (sid, n) = row?;
        map.insert(sid, n);
    }
    Ok(map)
}

fn load_project_tasks(
    conn: &Connection,
    canonical_project_id: i64,
    has_identity: bool,
) -> Result<Vec<TaskRow>> {
    let cols = table_columns_set(conn, "tasks")?;
    if cols.is_empty() {
        return Ok(Vec::new());
    }
    let outcome_sel = if cols.contains("outcome_classification") {
        "COALESCE(t.outcome_classification,'')"
    } else {
        "''"
    };
    let req_sel = if cols.contains("requirements_json") {
        "COALESCE(t.requirements_json,'[]')"
    } else {
        "'[]'"
    };
    let session_sel = if cols.contains("session_id") {
        "t.session_id"
    } else {
        "NULL"
    };
    let scope = project_scope_clause("t", has_identity);
    let sql = format!(
        "SELECT t.id, t.title, COALESCE(t.objective,''), COALESCE(t.status,''),
                {outcome_sel}, {req_sel}, {session_sel},
                COALESCE(t.updated_at, t.created_at, '')
         FROM tasks t
         WHERE {scope}
         ORDER BY COALESCE(t.updated_at, t.created_at, '') DESC
         LIMIT 100"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![canonical_project_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, String>(7)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, title, objective, status, outcome, req_json, session_id, updated_at) = row?;
        out.push(TaskRow {
            id,
            title,
            objective,
            status,
            outcome,
            requirements: parse_string_list(&req_json),
            session_id,
            updated_at,
        });
    }
    Ok(out)
}

fn session_objective_text(
    session: &SessionMeta,
    events: &[EventRow],
    meta: &BTreeMap<i64, EventMeta>,
) -> String {
    let mut objective: Option<String> = None;
    for ev in events {
        if ev.role != "user" || ev.event_type != "message" {
            continue;
        }
        let cleaned = clean_user_text(&ev.content);
        if cleaned.is_empty()
            || is_control_text(&cleaned)
            || is_non_human_message(&cleaned)
            || is_trivial_meta_directive(&cleaned)
        {
            continue;
        }
        if let Some(m) = meta.get(&ev.id) {
            if m.is_duplicate || m.provenance == "control_message" {
                continue;
            }
            if !m.provenance.is_empty() && m.provenance != "human" {
                continue;
            }
        }
        let text = collapse_whitespace(&cleaned);
        if text.chars().count() >= 3 {
            objective = Some(truncate_chars(&text, 160));
        }
    }
    objective
        .or_else(|| {
            session
                .title
                .as_deref()
                .map(clean_user_text)
                .map(|t| truncate_chars(&t, 160))
                .filter(|t| !t.is_empty())
        })
        .unwrap_or_else(|| "Untitled session".to_string())
}

fn latest_session_id(
    sessions: &[SessionMeta],
    session_last_ts: &BTreeMap<String, String>,
) -> Option<String> {
    let mut best_id: Option<String> = None;
    let mut best_key: Option<(i64, String)> = None;
    for s in sessions {
        let ts = session_last_ts.get(&s.id).cloned().unwrap_or_default();
        let key = (ts_sort_key(Some(&ts)), ts);
        let replace = match &best_key {
            None => true,
            Some(b) => key.0 > b.0 || (key.0 == b.0 && key.1 > b.1),
        };
        if replace {
            best_key = Some(key);
            best_id = Some(s.id.clone());
        }
    }
    best_id
}

// ---------------------------------------------------------------------------
// CWD -> canonical project resolution
// ---------------------------------------------------------------------------

pub fn resolve_project_for_cwd(conn: &Connection, cwd: &std::path::Path) -> Result<Option<i64>> {
    let cwd_norm = normalize_path_for_match(&cwd.to_string_lossy());
    if cwd_norm.is_empty() {
        return Ok(None);
    }
    let has_identity = crate::adapters::table_exists(conn, "project_identity")?;
    let mut candidates: Vec<(String, i64)> = Vec::new();

    {
        let mut stmt = conn.prepare("SELECT id, root_path FROM projects ORDER BY id ASC")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        let mut raw = Vec::new();
        for row in rows {
            raw.push(row?);
        }
        for (id, root) in raw {
            let norm = normalize_path_for_match(&root);
            if norm.is_empty() {
                continue;
            }
            let canonical = canonical_project_id(conn, id)?;
            candidates.push((norm, canonical));
        }
    }

    if crate::adapters::table_exists(conn, "project_path_aliases")? {
        let mut stmt = conn.prepare(
            "SELECT alias_path, COALESCE(canonical_project_id, project_id)
             FROM project_path_aliases",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let mut raw = Vec::new();
        for row in rows {
            raw.push(row?);
        }
        for (alias, project_id) in raw {
            let norm = normalize_path_for_match(&alias);
            if norm.is_empty() {
                continue;
            }
            let canonical = if has_identity {
                canonical_project_id(conn, project_id)?
            } else {
                project_id
            };
            candidates.push((norm, canonical));
        }
    }

    // Session cwd is a useful fallback for projects whose recorded root path
    // changed or was normalized differently.
    {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT cwd, project_id FROM sessions
             WHERE cwd IS NOT NULL AND trim(cwd) != '' AND project_id IS NOT NULL",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        let mut raw = Vec::new();
        for row in rows {
            raw.push(row?);
        }
        for (cwd_value, project_id) in raw {
            let norm = normalize_path_for_match(&cwd_value);
            if norm.is_empty() {
                continue;
            }
            let canonical = canonical_project_id(conn, project_id)?;
            candidates.push((norm, canonical));
        }
    }

    candidates.sort_by(|a, b| {
        b.0.chars()
            .count()
            .cmp(&a.0.chars().count())
            .then_with(|| a.1.cmp(&b.1))
    });
    for (candidate, project_id) in candidates {
        if path_prefix_match(&candidate, &cwd_norm) {
            return Ok(Some(project_id));
        }
    }
    Ok(None)
}

/// Resolve the recorded root path for a project (canonical alias aware).
/// Freshness checks must always use this root rather than the process cwd.
pub fn project_root_path(conn: &Connection, project_id: i64) -> Result<Option<PathBuf>> {
    let canonical = canonical_project_id(conn, project_id)?;
    let load = |pid: i64| -> Result<Option<String>> {
        let root: Option<String> = conn
            .query_row(
                "SELECT root_path FROM projects WHERE id = ?1",
                params![pid],
                |r| r.get(0),
            )
            .optional()?;
        Ok(root)
    };
    let mut root = load(canonical)?;
    if root.as_deref().map(|s| s.trim().is_empty()).unwrap_or(true) && canonical != project_id {
        root = load(project_id)?;
    }
    Ok(root
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from))
}

// ---------------------------------------------------------------------------
// Unified project intelligence analysis
// ---------------------------------------------------------------------------

fn analyze_project(conn: &Connection, project_id: i64) -> Result<Option<ProjectAnalysis>> {
    let Some(project) = load_project(conn, project_id)? else {
        return Ok(None);
    };
    let has_identity = crate::adapters::table_exists(conn, "project_identity")?;
    let scope = project_scope_clause("s", has_identity);
    let mut redactor = LocalRedactor::new(&project.root_path);

    let mut sessions: Vec<SessionMeta> = Vec::new();
    {
        let sql = format!(
            "SELECT s.id, s.source_name, s.title, s.primary_model, s.started_at, s.ended_at,
                    COALESCE(s.user_turns,0), COALESCE(s.assistant_turns,0), s.project_id
             FROM sessions s
             WHERE {scope}
             ORDER BY COALESCE(s.ended_at, s.started_at, '') ASC, s.id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![project.id], |r| {
            Ok(SessionMeta {
                id: r.get(0)?,
                source_name: r.get(1)?,
                title: r.get(2)?,
                primary_model: r.get(3)?,
                started_at: r.get(4)?,
                ended_at: r.get(5)?,
                user_turns: r.get(6)?,
                assistant_turns: r.get(7)?,
                project_id: r.get(8)?,
            })
        })?;
        for row in rows {
            sessions.push(row?);
        }
    }

    let mut active_sources: BTreeSet<String> = BTreeSet::new();
    let mut active_models: BTreeSet<String> = BTreeSet::new();
    for s in &sessions {
        if !s.source_name.trim().is_empty() {
            active_sources.insert(s.source_name.clone());
        }
        if let Some(model) = s
            .primary_model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty() && *m != "unknown" && *m != "default")
        {
            active_models.insert(model.to_string());
        }
    }
    {
        let sql = format!(
            "SELECT DISTINCT mu.model
             FROM model_usage mu JOIN sessions s ON s.id = mu.session_id
             WHERE {scope} AND mu.model IS NOT NULL AND trim(mu.model) != ''"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![project.id], |r| r.get::<_, String>(0))?;
        for row in rows {
            let model = row?;
            let trimmed = model.trim();
            if !trimmed.is_empty() && trimmed != "unknown" && trimmed != "default" {
                active_models.insert(trimmed.to_string());
            }
        }
    }

    let mut last_active_at: Option<String> = None;
    for s in &sessions {
        update_max_ts(&mut last_active_at, s.ended_at.as_deref());
        update_max_ts(&mut last_active_at, s.started_at.as_deref());
    }

    let mut events_by_session: BTreeMap<String, Vec<EventRow>> = BTreeMap::new();
    {
        let sql = format!(
            "SELECT e.id, e.session_id, e.seq, e.timestamp, e.role, e.event_type, e.model,
                    COALESCE(e.content,''), e.tool_name, COALESCE(e.is_error,0)
             FROM events e JOIN sessions s ON s.id = e.session_id
             WHERE {scope} AND e.event_type IN ('tool_use','tool_result','message')
             ORDER BY e.session_id ASC, e.seq ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![project.id], |r| {
            Ok(EventRow {
                id: r.get(0)?,
                session_id: r.get(1)?,
                seq: r.get(2)?,
                timestamp: r.get(3)?,
                role: r.get(4)?,
                event_type: r.get(5)?,
                model: r.get(6)?,
                content: r.get(7)?,
                tool_name: r.get(8)?,
                is_error: r.get::<_, i64>(9)? != 0,
            })
        })?;
        for row in rows {
            let ev = row?;
            update_max_ts(&mut last_active_at, ev.timestamp.as_deref());
            if let Some(model) = ev
                .model
                .as_deref()
                .map(str::trim)
                .filter(|m| !m.is_empty() && *m != "unknown" && *m != "default")
            {
                active_models.insert(model.to_string());
            }
            events_by_session
                .entry(ev.session_id.clone())
                .or_default()
                .push(ev);
        }
    }

    let tc_errors = load_scoped_tc_errors(conn, Some(project.id), has_identity)?;
    let event_meta = load_scoped_event_meta(conn, Some(project.id), has_identity)?;
    let interruptions_by_session = load_scoped_interruptions(conn, Some(project.id), has_identity)?;
    let tool_uses = build_tool_uses(&events_by_session, &project.root_path, &tc_errors);
    let tasks = load_project_tasks(conn, project.id, has_identity)?;

    let mut session_last_ts: BTreeMap<String, String> = BTreeMap::new();
    for s in &sessions {
        let mut ts: Option<String> = None;
        update_max_ts(&mut ts, s.ended_at.as_deref());
        update_max_ts(&mut ts, s.started_at.as_deref());
        if let Some(evs) = events_by_session.get(&s.id) {
            for ev in evs {
                update_max_ts(&mut ts, ev.timestamp.as_deref());
            }
        }
        if let Some(t) = ts {
            session_last_ts.insert(s.id.clone(), t);
        }
    }
    let latest_session = latest_session_id(&sessions, &session_last_ts);

    // Latest human objective and task objective.
    let mut human_candidate: Option<(String, String, Option<String>)> = None;
    for s in &sessions {
        if let Some(evs) = events_by_session.get(&s.id) {
            for ev in evs {
                if ev.role != "user" || ev.event_type != "message" {
                    continue;
                }
                let cleaned = clean_user_text(&ev.content);
                if cleaned.is_empty()
                    || is_control_text(&cleaned)
                    || is_non_human_message(&cleaned)
                    || is_trivial_meta_directive(&cleaned)
                {
                    continue;
                }
                if let Some(meta) = event_meta.get(&ev.id) {
                    if meta.is_duplicate || meta.provenance == "control_message" {
                        continue;
                    }
                    if !meta.provenance.is_empty() && meta.provenance != "human" {
                        continue;
                    }
                }
                let text = truncate_chars(&collapse_whitespace(&cleaned), 1000);
                if text.chars().count() < 3 {
                    continue;
                }
                let replace = match &human_candidate {
                    None => true,
                    Some((_, _, current_ts)) => match (
                        current_ts.as_deref().and_then(parse_ts),
                        ev.timestamp.as_deref().and_then(parse_ts),
                    ) {
                        (Some(a), Some(b)) => b >= a,
                        _ => true,
                    },
                };
                if replace {
                    human_candidate = Some((s.id.clone(), text, ev.timestamp.clone()));
                }
            }
        }
    }
    let task_candidate: Option<(Option<String>, String, Option<String>)> = tasks
        .iter()
        .find(|t| {
            let text = format!("{}{}", t.objective, t.title);
            !text.trim().is_empty() && !is_non_human_message(&text)
        })
        .map(|t| {
            let raw_text = if !t.objective.trim().is_empty() {
                t.objective.as_str()
            } else {
                t.title.as_str()
            };
            let text = clean_user_text(raw_text);
            let sid = t.session_id.clone().filter(|x| !x.trim().is_empty());
            let ts = if t.updated_at.trim().is_empty() {
                None
            } else {
                Some(t.updated_at.clone())
            };
            (sid, text, ts)
        });
    let (objective_raw, objective_session): (Option<String>, Option<String>) =
        match (&human_candidate, &task_candidate) {
            (Some((sid, text, ts)), Some((tsid, ttext, tts))) => {
                let human_newer = match (
                    ts.as_deref().and_then(parse_ts),
                    tts.as_deref().and_then(parse_ts),
                ) {
                    (Some(a), Some(b)) => a >= b,
                    _ => true,
                };
                if human_newer {
                    (Some(text.clone()), Some(sid.clone()))
                } else {
                    (
                        Some(ttext.clone()),
                        tsid.clone().or_else(|| Some(sid.clone())),
                    )
                }
            }
            (Some((sid, text, _)), None) => (Some(text.clone()), Some(sid.clone())),
            (None, Some((tsid, ttext, _))) => (Some(ttext.clone()), tsid.clone()),
            (None, None) => (None, None),
        };
    let last_objective = objective_raw.map(|t| {
        let cleaned = clean_user_text(&t);
        redactor.redact(&truncate_chars(&collapse_whitespace(&cleaned), 600))
    });
    let last_session_id = objective_session
        .filter(|s| !s.trim().is_empty())
        .or_else(|| latest_session.clone());

    // Command aggregation.
    let mut command_aggs: BTreeMap<String, CommandAgg> = BTreeMap::new();
    for tu in &tool_uses {
        if !tu.is_shell {
            continue;
        }
        let Some(cmd) = tu.command.as_deref() else {
            continue;
        };
        let normalized = collapse_whitespace(cmd);
        if normalized.is_empty() {
            continue;
        }
        let key = normalized.to_ascii_lowercase();
        let display = redactor.redact(&truncate_chars(&normalized, 160));
        let entry = command_aggs.entry(key).or_default();
        if entry.display.is_empty() {
            entry.display = display;
        }
        match command_outcome(tu) {
            CommandOutcome::ConfirmedSuccess => entry.success += 1,
            CommandOutcome::ConfirmedFailure => entry.failure += 1,
            CommandOutcome::OutcomeUnavailable => entry.unconfirmed += 1,
        }
        entry.sessions.insert(tu.session_id.clone());
        if entry.event_ids.len() < 12 {
            entry.event_ids.push(tu.event_id);
        }
        update_max_ts(&mut entry.last_ts, tu.timestamp.as_deref());
    }

    let mut verified_commands: Vec<VerifiedCommand> = command_aggs
        .iter()
        .filter(|(key, agg)| is_verification_command(key) && agg.success > 0)
        .map(|(_, agg)| VerifiedCommand {
            command: agg.display.clone(),
            success_count: agg.success as i64,
            failure_count: agg.failure as i64,
            unconfirmed_count: agg.unconfirmed,
            evidence_refs: build_refs(&agg.event_ids, &agg.sessions, 12),
        })
        .collect();
    verified_commands.sort_by(|a, b| {
        (b.success_count + b.failure_count + b.unconfirmed_count as i64)
            .cmp(&(a.success_count + a.failure_count + a.unconfirmed_count as i64))
            .then_with(|| b.success_count.cmp(&a.success_count))
            .then_with(|| a.command.cmp(&b.command))
    });
    verified_commands.truncate(12);

    let mut command_list: Vec<&CommandAgg> = command_aggs.values().collect();
    command_list.sort_by(|a, b| {
        (b.success + b.failure + b.unconfirmed)
            .cmp(&(a.success + a.failure + a.unconfirmed))
            .then_with(|| ts_sort_key(b.last_ts.as_deref()).cmp(&ts_sort_key(a.last_ts.as_deref())))
            .then_with(|| a.display.cmp(&b.display))
    });
    let commands_attempted: Vec<String> = command_list
        .iter()
        .map(|agg| {
            let status = if agg.failure > 0 && agg.success > 0 {
                let mut line = format!("mixed ({} pass, {} fail", agg.success, agg.failure);
                if agg.unconfirmed > 0 {
                    line.push_str(&format!(", {} unconfirmed", agg.unconfirmed));
                }
                line.push(')');
                line
            } else if agg.failure > 0 {
                let mut line = format!("fail ({} run(s)", agg.failure);
                if agg.unconfirmed > 0 {
                    line.push_str(&format!(", {} unconfirmed", agg.unconfirmed));
                }
                line.push(')');
                line
            } else if agg.success > 0 {
                let mut line = format!("pass ({} run(s)", agg.success);
                if agg.unconfirmed > 0 {
                    line.push_str(&format!(", {} unconfirmed", agg.unconfirmed));
                }
                line.push(')');
                line
            } else {
                format!("unconfirmed ({} run(s))", agg.unconfirmed)
            };
            format!("`{}` - {}", agg.display, status)
        })
        .collect();

    let mut verification_performed: Vec<String> = command_aggs
        .iter()
        .filter(|(key, agg)| is_verification_command(key) && agg.success > 0)
        .map(|(_, agg)| {
            let mut line = format!("`{}` passed {} time(s)", agg.display, agg.success);
            if agg.failure > 0 {
                line.push_str(&format!(" ({} failure(s))", agg.failure));
            }
            if agg.unconfirmed > 0 {
                line.push_str(&format!(" ({} unconfirmed run(s))", agg.unconfirmed));
            }
            line
        })
        .collect();
    verification_performed.sort();
    verification_performed.dedup();
    for t in &tasks {
        if verification_performed.len() >= 12 {
            break;
        }
        if t.status == "verified_pass" || t.outcome == "verified_pass" {
            let raw = if !t.objective.trim().is_empty() {
                t.objective.as_str()
            } else {
                t.title.as_str()
            };
            let title = redactor.redact(&truncate_chars(&collapse_whitespace(raw), 160));
            let line = format!("Task verified: {}", title);
            if !verification_performed.contains(&line) {
                verification_performed.push(line);
            }
        }
    }

    let mut known_failures: Vec<String> = Vec::new();
    let mut failed_cmds: Vec<&CommandAgg> = command_aggs
        .values()
        .filter(|agg| agg.failure > 0)
        .collect();
    failed_cmds.sort_by(|a, b| {
        b.failure
            .cmp(&a.failure)
            .then_with(|| a.display.cmp(&b.display))
    });
    for agg in failed_cmds.into_iter().take(12) {
        let mut line = format!("Command `{}` failed {} time(s)", agg.display, agg.failure);
        if agg.success > 0 {
            line.push_str(&format!(" ({} pass)", agg.success));
        }
        if agg.unconfirmed > 0 {
            line.push_str(&format!(" ({} unconfirmed)", agg.unconfirmed));
        }
        known_failures.push(line);
    }

    // Central file hotspots.
    let mut file_aggs: BTreeMap<String, FileAgg> = BTreeMap::new();
    for tu in &tool_uses {
        let (Some(display_raw), Some(key)) = (tu.file_display.as_deref(), tu.file_key.as_deref())
        else {
            continue;
        };
        let counts = tu.is_read || (tu.is_edit && !tu.is_error);
        if !counts {
            continue;
        }
        let display = redactor.redact(&truncate_chars(display_raw, 240));
        let entry = file_aggs.entry(key.to_string()).or_default();
        if entry.display.is_empty() {
            entry.display = display;
        }
        if tu.is_read {
            entry.read_count += 1;
            *entry
                .read_by_session
                .entry(tu.session_id.clone())
                .or_insert(0) += 1;
            entry.sessions.insert(tu.session_id.clone());
            if entry.event_ids.len() < 12 {
                entry.event_ids.push(tu.event_id);
            }
            update_max_ts(&mut entry.last_ts, tu.timestamp.as_deref());
        }
        if tu.is_edit && !tu.is_error {
            entry.edit_count += 1;
            entry.sessions.insert(tu.session_id.clone());
            if entry.event_ids.len() < 12 {
                entry.event_ids.push(tu.event_id);
            }
            update_max_ts(&mut entry.last_ts, tu.timestamp.as_deref());
        }
    }
    let mut central_files: Vec<FileHotspot> = file_aggs
        .values()
        .map(|agg| {
            let repeated = agg.read_by_session.values().filter(|v| **v >= 2).count() as i64;
            FileHotspot {
                path: agg.display.clone(),
                read_count: agg.read_count,
                edit_count: agg.edit_count,
                session_count: agg.sessions.len() as i64,
                repeated_read_sessions: repeated,
                evidence_refs: build_refs(&agg.event_ids, &agg.sessions, 10),
            }
        })
        .collect();
    central_files.sort_by(|a, b| {
        (b.read_count + b.edit_count)
            .cmp(&(a.read_count + a.edit_count))
            .then_with(|| b.edit_count.cmp(&a.edit_count))
            .then_with(|| b.read_count.cmp(&a.read_count))
            .then_with(|| a.path.cmp(&b.path))
    });
    central_files.truncate(20);

    // Recurring blockers.
    let mut blocker_aggs: BTreeMap<String, BlockerAgg> = BTreeMap::new();
    let mut matched_result_ids: BTreeSet<i64> = BTreeSet::new();
    for tu in &tool_uses {
        if let Some(rid) = tu.result_event_id {
            matched_result_ids.insert(rid);
        }
        if !tu.is_error {
            continue;
        }
        let raw_content = tu.result_content.as_deref().unwrap_or(&tu.content);
        let content = if raw_content.trim().is_empty() {
            tu.tool_name.as_str()
        } else {
            raw_content
        };
        let signature = classify_error_signature(content);
        let clean_content = clean_tool_error_message(content);
        let sample = redactor.redact(&truncate_chars(&collapse_whitespace(&clean_content), 200));
        let entry = blocker_aggs
            .entry(signature.clone())
            .or_insert_with(|| BlockerAgg {
                signature,
                ..Default::default()
            });
        if entry.sample.is_empty() {
            entry.sample = sample;
        }
        entry.occurrences += 1;
        entry.sessions.insert(tu.session_id.clone());
        let ref_id = tu.result_event_id.unwrap_or(tu.event_id);
        if entry.event_ids.len() < 12 && !entry.event_ids.contains(&ref_id) {
            entry.event_ids.push(ref_id);
        }
        update_max_ts(&mut entry.last_seen, tu.timestamp.as_deref());
    }
    for evs in events_by_session.values() {
        for ev in evs {
            if ev.event_type == "tool_result" && ev.is_error && !matched_result_ids.contains(&ev.id)
            {
                let signature = classify_error_signature(&ev.content);
                let clean_content = clean_tool_error_message(&ev.content);
                let sample =
                    redactor.redact(&truncate_chars(&collapse_whitespace(&clean_content), 200));
                let entry = blocker_aggs
                    .entry(signature.clone())
                    .or_insert_with(|| BlockerAgg {
                        signature,
                        ..Default::default()
                    });
                if entry.sample.is_empty() {
                    entry.sample = sample;
                }
                entry.occurrences += 1;
                entry.sessions.insert(ev.session_id.clone());
                if entry.event_ids.len() < 12 && !entry.event_ids.contains(&ev.id) {
                    entry.event_ids.push(ev.id);
                }
                update_max_ts(&mut entry.last_seen, ev.timestamp.as_deref());
            }
        }
    }
    let mut known_blockers: Vec<RecurringBlocker> = blocker_aggs
        .into_values()
        .filter(|agg| agg.occurrences >= 2)
        .map(|agg| RecurringBlocker {
            signature: agg.signature,
            sample: agg.sample,
            occurrences: agg.occurrences,
            session_count: agg.sessions.len() as i64,
            last_seen: agg.last_seen,
            evidence_refs: build_refs(&agg.event_ids, &agg.sessions, 10),
        })
        .collect();
    known_blockers.sort_by(|a, b| {
        b.occurrences
            .cmp(&a.occurrences)
            .then_with(|| b.session_count.cmp(&a.session_count))
            .then_with(|| a.signature.cmp(&b.signature))
    });
    known_blockers.truncate(12);
    for blocker in &known_blockers {
        if known_failures.len() >= 12 {
            break;
        }
        known_failures.push(format!(
            "{} ({} occurrence(s), {} session(s)): {}",
            blocker.signature, blocker.occurrences, blocker.session_count, blocker.sample
        ));
    }
    known_failures.truncate(12);

    // Recent changes: successful edits plus completed task summaries.
    let mut recent_changes: Vec<EvidenceItem> = Vec::new();
    let mut edit_changes: Vec<(Option<String>, EvidenceItem)> = Vec::new();
    for tu in &tool_uses {
        if tu.is_edit && !tu.is_error {
            if let Some(display_raw) = tu.file_display.as_deref() {
                let display = redactor.redact(&truncate_chars(display_raw, 160));
                let summary = redactor.redact(&format!("Edited {} with {}", display, tu.tool_name));
                edit_changes.push((
                    tu.timestamp.clone(),
                    EvidenceItem {
                        kind: "file_edit".to_string(),
                        summary,
                        timestamp: tu.timestamp.clone(),
                        evidence_refs: vec![
                            format!("event:{}", tu.event_id),
                            format!("session:{}", tu.session_id),
                        ],
                    },
                ));
            }
        }
    }
    edit_changes.sort_by_key(|a| std::cmp::Reverse(ts_sort_key(a.0.as_deref())));
    for (_, item) in edit_changes.into_iter().take(12) {
        recent_changes.push(item);
    }
    for t in &tasks {
        if recent_changes.len() >= 16 {
            break;
        }
        if t.status == "verified_pass"
            || t.status == "verified_fail"
            || t.outcome == "verified_pass"
            || t.outcome == "claimed_resolved"
        {
            let clean_title = clean_user_text(&t.title);
            let clean_objective = clean_user_text(&t.objective);
            let title = redactor.redact(&truncate_chars(&collapse_whitespace(&clean_title), 120));
            let objective =
                redactor.redact(&truncate_chars(&collapse_whitespace(&clean_objective), 160));
            let status_label = if t.status.trim().is_empty() {
                "completed"
            } else {
                t.status.as_str()
            };
            let summary = if objective.is_empty() {
                format!("Task {}: {}", status_label, title)
            } else {
                format!("Task {}: {} - {}", status_label, title, objective)
            };
            recent_changes.push(EvidenceItem {
                kind: "completed_task".to_string(),
                summary,
                timestamp: if t.updated_at.trim().is_empty() {
                    None
                } else {
                    Some(t.updated_at.clone())
                },
                evidence_refs: vec![format!("task:{}", t.id)],
            });
        }
    }
    recent_changes.sort_by(|a, b| {
        ts_sort_key(b.timestamp.as_deref()).cmp(&ts_sort_key(a.timestamp.as_deref()))
    });
    recent_changes.truncate(12);

    // Confirmed vs assistant-proposed changes for handoff.
    let target_session = last_session_id.clone().or_else(|| latest_session.clone());
    let mut confirmed_changes: Vec<(Option<String>, HandoffActionItem)> = Vec::new();
    for tu in &tool_uses {
        let in_target = target_session
            .as_deref()
            .map(|sid| sid == tu.session_id)
            .unwrap_or(true);
        if !in_target || tu.is_error {
            continue;
        }
        if tu.is_edit {
            if let Some(display_raw) = tu.file_display.as_deref() {
                let display = redactor.redact(&truncate_chars(display_raw, 160));
                let summary = redactor.redact(&format!("Edited {} with {}", display, tu.tool_name));
                confirmed_changes.push((
                    tu.timestamp.clone(),
                    HandoffActionItem {
                        summary,
                        file: Some(display),
                        confirmed: true,
                        evidence_refs: vec![
                            format!("event:{}", tu.event_id),
                            format!("session:{}", tu.session_id),
                        ],
                    },
                ));
            }
        } else if tu.is_shell {
            if let Some(cmd) = tu.command.as_deref() {
                if cmd.to_ascii_lowercase().contains("git commit") {
                    let cmd_disp = redactor.redact(&truncate_chars(&collapse_whitespace(cmd), 140));
                    confirmed_changes.push((
                        tu.timestamp.clone(),
                        HandoffActionItem {
                            summary: format!("Committed changes: {}", cmd_disp),
                            file: None,
                            confirmed: true,
                            evidence_refs: vec![
                                format!("event:{}", tu.event_id),
                                format!("session:{}", tu.session_id),
                            ],
                        },
                    ));
                }
            }
        }
    }
    confirmed_changes.sort_by_key(|a| std::cmp::Reverse(ts_sort_key(a.0.as_deref())));
    let mut proposed_changes: Vec<(Option<String>, HandoffActionItem)> = Vec::new();
    if let Some(sid) = target_session.as_deref() {
        if let Some(evs) = events_by_session.get(sid) {
            for ev in evs {
                if ev.role != "assistant" || ev.event_type != "message" {
                    continue;
                }
                let text = collapse_whitespace(&ev.content);
                if text.chars().count() < 12 || !is_assistant_proposal(&text) {
                    continue;
                }
                let snippet = redactor.redact(&truncate_chars(&text, 180));
                proposed_changes.push((
                    ev.timestamp.clone(),
                    HandoffActionItem {
                        summary: format!("Assistant proposed: {}", snippet),
                        file: None,
                        confirmed: false,
                        evidence_refs: vec![
                            format!("event:{}", ev.id),
                            format!("session:{}", ev.session_id),
                        ],
                    },
                ));
            }
        }
    }
    proposed_changes.sort_by_key(|a| std::cmp::Reverse(ts_sort_key(a.0.as_deref())));
    proposed_changes.truncate(4);
    let mut changes_made: Vec<HandoffActionItem> = Vec::new();
    for (_, item) in confirmed_changes.into_iter().take(12) {
        changes_made.push(item);
    }
    for (_, item) in proposed_changes {
        changes_made.push(item);
    }

    // Decisions and repeated constraints.
    let mut decision_map: BTreeMap<String, DecisionAgg> = BTreeMap::new();
    for s in &sessions {
        if let Some(evs) = events_by_session.get(&s.id) {
            for ev in evs {
                if ev.role != "user" || ev.event_type != "message" {
                    continue;
                }
                let cleaned = clean_user_text(&ev.content);
                if cleaned.is_empty()
                    || is_control_text(&cleaned)
                    || is_non_human_message(&cleaned)
                    || is_trivial_meta_directive(&cleaned)
                {
                    continue;
                }
                if let Some(meta) = event_meta.get(&ev.id) {
                    if meta.is_duplicate || meta.provenance == "control_message" {
                        continue;
                    }
                    if !meta.provenance.is_empty() && meta.provenance != "human" {
                        continue;
                    }
                }
                let text = collapse_whitespace(&cleaned);
                let len = text.chars().count();
                if !(8..=600).contains(&len) {
                    continue;
                }
                let lower = text.to_ascii_lowercase();
                let is_constraint = has_constraint_cue(&lower);
                let display = redactor.redact(&truncate_chars(&text, 240));
                let entry = decision_map.entry(lower).or_insert_with(|| DecisionAgg {
                    display: display.clone(),
                    latest_ts: None,
                    count: 0,
                    is_constraint: false,
                });
                entry.display = display;
                entry.count += 1;
                entry.is_constraint = entry.is_constraint || is_constraint;
                update_max_ts(&mut entry.latest_ts, ev.timestamp.as_deref());
            }
        }
    }
    let mut decision_items: Vec<(String, DecisionAgg)> = decision_map
        .into_iter()
        .filter(|(_, agg)| agg.is_constraint || agg.count >= 2)
        .collect();
    for t in &tasks {
        for req in &t.requirements {
            let cleaned = clean_user_text(req);
            if is_trivial_meta_directive(&cleaned) {
                continue;
            }
            let text = collapse_whitespace(&cleaned);
            if text.chars().count() < 6 {
                continue;
            }
            let key = text.to_ascii_lowercase();
            if decision_items.iter().any(|(k, _)| k == &key) {
                continue;
            }
            let display = redactor.redact(&truncate_chars(&text, 240));
            let latest_ts = if t.updated_at.trim().is_empty() {
                None
            } else {
                Some(t.updated_at.clone())
            };
            decision_items.push((
                key,
                DecisionAgg {
                    display,
                    latest_ts,
                    count: 1,
                    is_constraint: true,
                },
            ));
        }
    }
    decision_items.sort_by(|a, b| {
        ts_sort_key(b.1.latest_ts.as_deref())
            .cmp(&ts_sort_key(a.1.latest_ts.as_deref()))
            .then_with(|| b.1.count.cmp(&a.1.count))
            .then_with(|| a.1.display.cmp(&b.1.display))
    });
    let decisions_and_constraints: Vec<String> = decision_items
        .into_iter()
        .take(12)
        .map(|(_, agg)| agg.display)
        .collect();

    // Unresolved work: interrupted sessions, trailing errors, unanswered requests, unresolved tasks.
    let mut unresolved_work: Vec<String> = Vec::new();
    for s in sessions.iter().rev() {
        let evs = events_by_session
            .get(&s.id)
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let last = evs.last();
        let mut has_interruption = interruptions_by_session.get(&s.id).copied().unwrap_or(0) > 0;
        if !has_interruption {
            for ev in evs {
                let lower = ev.content.to_ascii_lowercase();
                if lower.contains("[request interrupted") || lower.contains("usage limit") {
                    has_interruption = true;
                    break;
                }
                if let Some(meta) = event_meta.get(&ev.id) {
                    if meta.intent == "interruption" {
                        has_interruption = true;
                        break;
                    }
                }
            }
        }
        let objective = session_objective_text(s, evs, &event_meta);
        if has_interruption {
            let line = redactor.redact(&format!("Interrupted session {}: {}", s.id, objective));
            if !unresolved_work.contains(&line) {
                unresolved_work.push(line);
            }
        } else if let Some(last_ev) = last {
            if last_ev.is_error || (last_ev.event_type == "tool_result" && last_ev.is_error) {
                let sig = classify_error_signature(&last_ev.content);
                let clean_content = clean_tool_error_message(&last_ev.content);
                let sample =
                    redactor.redact(&truncate_chars(&collapse_whitespace(&clean_content), 140));
                let line = format!("Trailing error in session {}: {} ({})", s.id, sig, sample);
                if !unresolved_work.contains(&line) {
                    unresolved_work.push(line);
                }
            } else if last_ev.role == "user" && last_ev.event_type == "message" {
                let line = redactor.redact(&format!(
                    "Unanswered request in session {}: {}",
                    s.id, objective
                ));
                if !unresolved_work.contains(&line) {
                    unresolved_work.push(line);
                }
            }
        }
        if unresolved_work.len() >= 10 {
            break;
        }
    }
    for t in &tasks {
        if unresolved_work.len() >= 12 {
            break;
        }
        if t.status == "unresolved"
            || t.status == "verified_fail"
            || t.outcome == "claimed_unresolved"
            || t.outcome == "unresolved"
        {
            let clean_title = clean_user_text(&t.title);
            let clean_objective = clean_user_text(&t.objective);
            let title = redactor.redact(&truncate_chars(&collapse_whitespace(&clean_title), 120));
            let objective =
                redactor.redact(&truncate_chars(&collapse_whitespace(&clean_objective), 160));
            let line = if objective.is_empty() {
                format!("Unresolved task: {}", title)
            } else {
                format!("Unresolved task: {} - {}", title, objective)
            };
            if !unresolved_work.contains(&line) {
                unresolved_work.push(line);
            }
        }
    }

    let existing_instruction_files = check_instruction_files(&project.root_path);

    Ok(Some(ProjectAnalysis {
        project,
        last_active_at,
        session_count: sessions.len() as i64,
        active_sources: active_sources.into_iter().collect(),
        active_models: active_models.into_iter().collect(),
        last_objective,
        last_session_id,
        recent_changes,
        verified_commands,
        central_files,
        known_blockers,
        unresolved_work,
        existing_instruction_files,
        changes_made,
        decisions_and_constraints,
        commands_attempted,
        verification_performed,
        known_failures,
    }))
}

/// Project intelligence, derived once per scan and then served from the
/// prepared-facts cache. Instruction files are checked on disk every time.
pub fn get_project_intelligence(
    conn: &Connection,
    project_id: i64,
) -> Result<Option<ProjectIntelligence>> {
    let Some(project) = load_project(conn, project_id)? else {
        return Ok(None);
    };
    let has_identity = crate::adapters::table_exists(conn, "project_identity")?;
    let fingerprint = format!(
        "{}|{}",
        crate::prepared::evidence_fingerprint(
            conn,
            project.id,
            &project_scope_clause("s", has_identity)
        )?,
        project.root_path
    );
    let mut intel: Option<ProjectIntelligence> = crate::prepared::get_or_build(
        conn,
        &format!("project_intelligence:{}", project.id),
        &fingerprint,
        || build_project_intelligence(conn, project.id),
    )?;
    if let Some(intel) = intel.as_mut() {
        intel.existing_instruction_files = check_instruction_files(&project.root_path);
    }
    Ok(intel)
}

fn build_project_intelligence(
    conn: &Connection,
    project_id: i64,
) -> Result<Option<ProjectIntelligence>> {
    let Some(analysis) = analyze_project(conn, project_id)? else {
        return Ok(None);
    };
    Ok(Some(ProjectIntelligence {
        project_id: analysis.project.id,
        name: analysis.project.name.clone(),
        path: analysis.project.root_path.clone(),
        last_active_at: analysis.last_active_at.clone(),
        session_count: analysis.session_count,
        active_sources: analysis.active_sources.clone(),
        active_models: analysis.active_models.clone(),
        last_objective: analysis.last_objective.clone(),
        last_session_id: analysis.last_session_id.clone(),
        recent_changes: analysis.recent_changes.clone(),
        verified_commands: analysis.verified_commands.clone(),
        central_files: analysis.central_files.clone(),
        known_blockers: analysis.known_blockers.clone(),
        unresolved_work: analysis.unresolved_work.clone(),
        existing_instruction_files: analysis.existing_instruction_files.clone(),
    }))
}

// ---------------------------------------------------------------------------
// Handoff generation
// ---------------------------------------------------------------------------

fn truncate_markdown(markdown: String, max_chars: usize) -> String {
    if markdown.chars().count() <= max_chars {
        return markdown;
    }
    let marker = "\n...[truncated]";
    let marker_len = marker.chars().count();
    if max_chars <= marker_len {
        return markdown.chars().take(max_chars).collect();
    }
    let head: String = markdown.chars().take(max_chars - marker_len).collect();
    let head = match head.rfind(char::is_whitespace) {
        Some(idx) => {
            let candidate = head[..idx].trim_end();
            if candidate.is_empty() {
                head
            } else {
                candidate.to_string()
            }
        }
        None => head,
    };
    let mut out = head;
    out.push_str(marker);
    out
}

fn render_handoff_markdown(
    handoff: &ProjectHandoff,
    budget: HandoffBudget,
    caps: &BudgetCaps,
    recent_changes: &[EvidenceItem],
) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Handoff: {} (#{})",
        handoff.project_name, handoff.project_id
    );
    if budget == HandoffBudget::Compact {
        let _ = writeln!(out, "Budget: compact (~{} tokens)", caps.max_tokens);
    } else {
        let _ = writeln!(
            out,
            "Budget: {} (~{} tokens) | Generated: {}",
            budget.as_str(),
            caps.max_tokens,
            handoff.generated_at
        );
    }
    if !handoff.stale_warnings.is_empty() {
        let _ = writeln!(out, "\n> Stale context warnings:");
        for warning in &handoff.stale_warnings {
            let _ = writeln!(out, "> - {}", warning);
        }
    }
    let _ = writeln!(
        out,
        "\n## 1. Current Objective\n{}",
        handoff.current_objective
    );
    let _ = writeln!(
        out,
        "\n## 2. Implementation State\n{}",
        handoff.implementation_state
    );
    let _ = writeln!(out, "\n## 3. Changes Made");
    if handoff.changes_made.is_empty() {
        let _ = writeln!(out, "- None recorded.");
    } else {
        for item in &handoff.changes_made {
            let tag = if item.confirmed {
                "confirmed"
            } else {
                "proposed/unconfirmed"
            };
            let _ = writeln!(out, "- [{}] {}", tag, item.summary);
        }
    }
    let _ = writeln!(out, "\n## 4. Relevant Files");
    if handoff.relevant_files.is_empty() {
        let _ = writeln!(out, "- None recorded.");
    } else {
        for file in &handoff.relevant_files {
            let exists = match file.exists_on_disk {
                Some(true) => "exists",
                Some(false) => "missing",
                None => "unknown",
            };
            let modified = match file.modified_since_last_session {
                Some(true) => "modified since last session",
                Some(false) => "unchanged since last session",
                None => "freshness unknown",
            };
            let _ = writeln!(
                out,
                "- `{}` ({} read(s), {} edit(s), {}, {})",
                file.path, file.read_count, file.edit_count, exists, modified
            );
        }
    }
    let _ = writeln!(out, "\n## 5. Decisions & Constraints");
    if handoff.decisions_and_constraints.is_empty() {
        let _ = writeln!(out, "- None recorded.");
    } else {
        for decision in &handoff.decisions_and_constraints {
            let _ = writeln!(out, "- {}", decision);
        }
    }
    let _ = writeln!(out, "\n## 6. Commands Attempted");
    if handoff.commands_attempted.is_empty() {
        let _ = writeln!(out, "- None recorded.");
    } else {
        for cmd in &handoff.commands_attempted {
            let _ = writeln!(out, "- {}", cmd);
        }
    }
    let _ = writeln!(out, "\n## 7. Verification Performed");
    if handoff.verification_performed.is_empty() {
        let _ = writeln!(out, "- None recorded.");
    } else {
        for verification in &handoff.verification_performed {
            let _ = writeln!(out, "- {}", verification);
        }
    }
    let _ = writeln!(out, "\n## 8. Known Failures");
    if handoff.known_failures.is_empty() {
        let _ = writeln!(out, "- None recorded.");
    } else {
        for failure in &handoff.known_failures {
            let _ = writeln!(out, "- {}", failure);
        }
    }
    let _ = writeln!(out, "\n## 9. Outstanding Work");
    if handoff.outstanding_work.is_empty() {
        let _ = writeln!(out, "- None recorded.");
    } else {
        for item in &handoff.outstanding_work {
            let _ = writeln!(out, "- {}", item);
        }
    }
    let _ = writeln!(
        out,
        "\n## 10. Suggested Next Action\n{}",
        handoff.suggested_next_action
    );
    if budget != HandoffBudget::Compact && !handoff.evidence_refs.is_empty() {
        let refs: Vec<&str> = handoff
            .evidence_refs
            .iter()
            .take(8)
            .map(|r| r.as_str())
            .collect();
        let _ = writeln!(out, "\n## Evidence Refs\n{}", refs.join(", "));
    }
    if budget == HandoffBudget::Detailed {
        let _ = writeln!(out, "\n## Recent Changes");
        if recent_changes.is_empty() {
            let _ = writeln!(out, "- None recorded.");
        } else {
            for item in recent_changes.iter().take(caps.recent_changes) {
                let _ = writeln!(
                    out,
                    "- {} ({})",
                    truncate_chars(&item.summary, caps.item_chars),
                    item.timestamp.as_deref().unwrap_or("unknown time")
                );
            }
        }
        if !handoff.evidence_refs.is_empty() {
            let _ = writeln!(out, "\n## All Evidence Refs");
            for reference in &handoff.evidence_refs {
                let _ = writeln!(out, "- {}", reference);
            }
        }
    }
    out
}

pub fn generate_project_handoff(
    conn: &Connection,
    project_id: i64,
    budget: HandoffBudget,
    repo_path_override: Option<&std::path::Path>,
) -> Result<ProjectHandoff> {
    let analysis = analyze_project(conn, project_id)?
        .ok_or_else(|| anyhow!("project {project_id} not found"))?;
    let generated_at = now_rfc3339();
    let caps = caps_for(budget);
    let repo_path: PathBuf = repo_path_override
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| PathBuf::from(&analysis.project.root_path));
    let mut redactor = LocalRedactor::new(&repo_path.to_string_lossy());
    let repo_available = crate::wsl::is_dir(&repo_path);
    let last_active_dt = analysis.last_active_at.as_deref().and_then(parse_ts);
    let mut stale_warnings: Vec<String> = Vec::new();
    let mut relevant_files: Vec<HandoffFileRef> = Vec::new();

    for hotspot in &analysis.central_files {
        let display_path = hotspot.path.clone();
        let checkable = !display_path.contains("[REDACTED_");
        let candidate_path = if checkable {
            let p = Path::new(&display_path);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                repo_path.join(p)
            }
        } else {
            PathBuf::new()
        };
        let (exists_on_disk, modified_since_last_session) = if repo_available && checkable {
            match std::fs::metadata(&candidate_path) {
                Ok(meta) => {
                    let modified = meta
                        .modified()
                        .ok()
                        .and_then(|st| st.duration_since(std::time::UNIX_EPOCH).ok())
                        .and_then(|d| {
                            DateTime::<Utc>::from_timestamp(d.as_secs() as i64, d.subsec_nanos())
                        });
                    let mut modified_flag: Option<bool> = None;
                    if let (Some(mdt), Some(last)) = (modified, last_active_dt) {
                        let is_newer = mdt > last;
                        modified_flag = Some(is_newer);
                        if is_newer {
                            let warning = redactor.redact(&truncate_chars(
                                &format!(
                                    "Referenced file `{}` was modified on disk after the last session.",
                                    truncate_path(&display_path, 80)
                                ),
                                160,
                            ));
                            if !stale_warnings.contains(&warning) {
                                stale_warnings.push(warning);
                            }
                        }
                    }
                    (Some(true), modified_flag)
                }
                Err(_) => {
                    let warning = redactor.redact(&truncate_chars(
                        &format!(
                            "Referenced file `{}` no longer exists on disk.",
                            truncate_path(&display_path, 80)
                        ),
                        160,
                    ));
                    if !stale_warnings.contains(&warning) {
                        stale_warnings.push(warning);
                    }
                    (Some(false), None)
                }
            }
        } else {
            (None, None)
        };
        relevant_files.push(HandoffFileRef {
            path: truncate_path(&display_path, caps.path_chars),
            exists_on_disk,
            modified_since_last_session,
            read_count: hotspot.read_count,
            edit_count: hotspot.edit_count,
            evidence_refs: hotspot.evidence_refs.clone(),
        });
    }
    relevant_files.truncate(caps.files);

    if repo_available {
        for instr in &analysis.existing_instruction_files {
            let p = repo_path.join(instr);
            if let Ok(meta) = std::fs::metadata(&p) {
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|st| st.duration_since(std::time::UNIX_EPOCH).ok())
                    .and_then(|d| {
                        DateTime::<Utc>::from_timestamp(d.as_secs() as i64, d.subsec_nanos())
                    });
                if let (Some(mdt), Some(last)) = (modified, last_active_dt) {
                    if mdt > last {
                        let warning = redactor.redact(&truncate_chars(
                            &format!(
                                "Instruction file `{}` changed on disk after the last session; re-read it.",
                                truncate_path(instr, 80)
                            ),
                            160,
                        ));
                        if !stale_warnings.contains(&warning) {
                            stale_warnings.push(warning);
                        }
                    }
                }
            }
        }
    }
    stale_warnings.truncate(caps.stale_warnings);

    let confirmed_items: Vec<&HandoffActionItem> = analysis
        .changes_made
        .iter()
        .filter(|c| c.confirmed)
        .collect();
    let proposed_items: Vec<&HandoffActionItem> = analysis
        .changes_made
        .iter()
        .filter(|c| !c.confirmed)
        .collect();
    let reserve_proposed =
        if !proposed_items.is_empty() && caps.changes > 1 && !confirmed_items.is_empty() {
            1
        } else {
            0
        };
    let confirmed_cap = caps.changes.saturating_sub(reserve_proposed);
    let mut selected_changes: Vec<&HandoffActionItem> = Vec::new();
    for item in confirmed_items.into_iter().take(confirmed_cap) {
        selected_changes.push(item);
    }
    for item in proposed_items
        .into_iter()
        .take(caps.changes.saturating_sub(selected_changes.len()))
    {
        selected_changes.push(item);
    }
    selected_changes.truncate(caps.changes);
    let changes_made: Vec<HandoffActionItem> = selected_changes
        .into_iter()
        .map(|item| HandoffActionItem {
            summary: truncate_chars(&item.summary, caps.item_chars),
            file: item
                .file
                .as_deref()
                .map(|f| truncate_path(f, caps.path_chars)),
            confirmed: item.confirmed,
            evidence_refs: item.evidence_refs.iter().take(4).cloned().collect(),
        })
        .collect();

    let decisions_and_constraints: Vec<String> = analysis
        .decisions_and_constraints
        .iter()
        .take(caps.decisions)
        .map(|d| truncate_chars(d, caps.item_chars))
        .collect();
    let commands_attempted: Vec<String> = analysis
        .commands_attempted
        .iter()
        .take(caps.commands)
        .map(|c| truncate_chars(c, caps.command_chars))
        .collect();
    let verification_performed: Vec<String> = analysis
        .verification_performed
        .iter()
        .take(caps.verification)
        .map(|v| truncate_chars(v, caps.command_chars))
        .collect();
    let known_failures: Vec<String> = analysis
        .known_failures
        .iter()
        .take(caps.failures)
        .map(|f| truncate_chars(f, caps.item_chars))
        .collect();
    let mut outstanding_work: Vec<String> = analysis
        .unresolved_work
        .iter()
        .take(caps.outstanding)
        .map(|o| truncate_chars(o, caps.item_chars))
        .collect();
    if outstanding_work.is_empty() {
        if let Some(blocker) = analysis.known_blockers.first() {
            outstanding_work.push(truncate_chars(
                &format!("Resolve recurring blocker: {}", blocker.signature),
                caps.item_chars,
            ));
        }
    }

    let objective_text = analysis
        .last_objective
        .as_deref()
        .map(clean_user_text)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "No recent objective recorded.".to_string());
    let current_objective = truncate_chars(&objective_text, caps.objective_chars);
    let confirmed_count = changes_made.iter().filter(|c| c.confirmed).count();
    let proposed_count = changes_made.iter().filter(|c| !c.confirmed).count();
    let passing_commands = analysis
        .verified_commands
        .iter()
        .filter(|c| c.success_count > 0)
        .count();
    let failing_commands = analysis
        .verified_commands
        .iter()
        .filter(|c| c.failure_count > 0)
        .count();
    let last_active = analysis.last_active_at.as_deref().unwrap_or("unknown");
    let state_raw = format!(
        "{} session(s) across {} source(s); last active {}. {} confirmed change(s) and {} proposed/unconfirmed item(s). {} verification command(s) passed and {} had failures. {} recurring blocker(s) and {} unresolved work item(s).",
        analysis.session_count,
        analysis.active_sources.len(),
        last_active,
        confirmed_count,
        proposed_count,
        passing_commands,
        failing_commands,
        analysis.known_blockers.len(),
        analysis.unresolved_work.len()
    );
    let implementation_state = truncate_chars(&redactor.redact(&state_raw), caps.state_chars);

    let suggested_raw = if !stale_warnings.is_empty() {
        format!(
            "Re-read changed or missing files before continuing: {}",
            stale_warnings[0]
        )
    } else if let Some(first) = analysis.unresolved_work.first() {
        format!("Resume the open work: {}", first)
    } else if let Some(blocker) = analysis.known_blockers.first() {
        format!(
            "Resolve the recurring blocker '{}' ({} occurrence(s) across {} session(s)), then re-run verification.",
            blocker.signature, blocker.occurrences, blocker.session_count
        )
    } else if let Some(cmd) = analysis
        .verified_commands
        .iter()
        .find(|c| c.success_count > 0)
        .map(|c| c.command.clone())
    {
        format!(
            "Continue from the current state and re-run `{}` to verify.",
            cmd
        )
    } else {
        "Review the repository state and continue from the last objective.".to_string()
    };
    let suggested_next_action = truncate_chars(
        &redactor.redact(&collapse_whitespace(&suggested_raw)),
        caps.suggested_chars,
    );

    let mut evidence_refs: Vec<String> = Vec::new();
    for item in &changes_made {
        for r in &item.evidence_refs {
            push_unique(&mut evidence_refs, r.clone());
        }
    }
    for file in &relevant_files {
        for r in &file.evidence_refs {
            push_unique(&mut evidence_refs, r.clone());
        }
    }
    for cmd in &analysis.verified_commands {
        for r in &cmd.evidence_refs {
            push_unique(&mut evidence_refs, r.clone());
        }
    }
    for blocker in &analysis.known_blockers {
        for r in &blocker.evidence_refs {
            push_unique(&mut evidence_refs, r.clone());
        }
    }
    for change in &analysis.recent_changes {
        for r in &change.evidence_refs {
            push_unique(&mut evidence_refs, r.clone());
        }
    }
    if let Some(sid) = analysis.last_session_id.as_deref() {
        push_unique(&mut evidence_refs, format!("session:{}", sid));
    }
    evidence_refs.truncate(caps.evidence_refs);

    let mut handoff = ProjectHandoff {
        budget,
        project_id: analysis.project.id,
        project_name: analysis.project.name.clone(),
        generated_at,
        current_objective,
        implementation_state,
        changes_made,
        relevant_files,
        decisions_and_constraints,
        commands_attempted,
        verification_performed,
        known_failures,
        outstanding_work,
        suggested_next_action,
        stale_warnings,
        evidence_refs,
        estimated_tokens: 0,
        markdown: String::new(),
    };
    let markdown = render_handoff_markdown(&handoff, budget, &caps, &analysis.recent_changes);
    let markdown = truncate_markdown(markdown, caps.max_chars);
    handoff.estimated_tokens = markdown.chars().count().div_ceil(4);
    handoff.markdown = markdown;
    Ok(handoff)
}

// ---------------------------------------------------------------------------
// Configuration diagnostics
// ---------------------------------------------------------------------------

fn coverage_pct(evaluated: i64, scheduled: i64) -> f64 {
    if scheduled > 0 {
        (evaluated as f64 / scheduled as f64) * 100.0
    } else {
        0.0
    }
}

pub fn compute_config_diagnostics(
    conn: &Connection,
    project_id: Option<i64>,
) -> Result<DiagnosticsReport> {
    let generated_at = now_rfc3339();
    let has_identity = crate::adapters::table_exists(conn, "project_identity")?;
    let scope_pid = match project_id {
        Some(pid) => Some(canonical_project_id(conn, pid)?),
        None => None,
    };
    let mut diagnostics: Vec<DiagnosticItem> = Vec::new();

    // 1. Output-token truncation in Arena runs.
    if crate::adapters::table_exists(conn, "arena_runs")?
        && crate::adapters::table_exists(conn, "arena_results")?
    {
        // Inspect columns dynamically so older databases without optional
        // pairing columns still work.
        let run_columns = table_columns_set(conn, "arena_runs")?;
        let benchmark_expr = if run_columns.contains("benchmark_id") {
            "COALESCE(benchmark_id, 0)"
        } else {
            "0"
        };
        let models_expr = if run_columns.contains("models_json") {
            "COALESCE(models_json, '[]')"
        } else {
            "'[]'"
        };
        let execution_mode_expr = if run_columns.contains("execution_mode") {
            "COALESCE(NULLIF(TRIM(execution_mode), ''), 'structured')"
        } else {
            "'structured'"
        };
        let context_hash_expr = if run_columns.contains("context_hash") {
            "COALESCE(context_hash, '')"
        } else {
            "''"
        };

        // Runs are only comparable when benchmark, models, execution mode, and
        // context match; otherwise a higher budget may belong to a different suite.
        type ArenaPairingKey = (i64, String, String, String);
        struct ArenaRunMeta {
            max_tokens: i64,
            total_requests: i64,
            pairing: ArenaPairingKey,
        }
        let mut run_meta: BTreeMap<i64, ArenaRunMeta> = BTreeMap::new();
        {
            let sql = format!(
                "SELECT id, max_output_tokens, COALESCE(total_requests,0),
                        {benchmark_expr}, {models_expr}, {execution_mode_expr}, {context_hash_expr}
                 FROM arena_runs"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                ))
            })?;
            for row in rows {
                let (
                    id,
                    max_tokens,
                    total_requests,
                    benchmark_id,
                    models_json,
                    execution_mode,
                    context_hash,
                ) = row?;
                run_meta.insert(
                    id,
                    ArenaRunMeta {
                        max_tokens,
                        total_requests,
                        pairing: (
                            benchmark_id,
                            models_json.trim().to_string(),
                            execution_mode.trim().to_string(),
                            context_hash.trim().to_string(),
                        ),
                    },
                );
            }
        }
        let mut run_results: BTreeMap<i64, RunResultAgg> = BTreeMap::new();
        {
            let mut stmt = conn.prepare(
                "SELECT id, run_id, status, COALESCE(error_message,'') FROM arena_results",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })?;
            for row in rows {
                let (id, run_id, status, error_message) = row?;
                let entry = run_results.entry(run_id).or_default();
                entry.total += 1;
                let status_lower = status.to_ascii_lowercase();
                if status_lower == "passed" || status_lower == "failed" {
                    entry.evaluated += 1;
                }
                let err_lower = error_message.to_ascii_lowercase();
                if err_lower.contains("finish_reason=length") || err_lower.contains("truncated") {
                    entry.truncated += 1;
                    if entry.truncated_ids.len() < 12 {
                        entry.truncated_ids.push(id);
                    }
                }
            }
        }
        let mut pair_budgets: BTreeMap<ArenaPairingKey, BTreeMap<i64, BudgetDiagAgg>> =
            BTreeMap::new();
        for (run_id, meta) in &run_meta {
            let results = run_results.get(run_id);
            let budgets = pair_budgets.entry(meta.pairing.clone()).or_default();
            let group = budgets.entry(meta.max_tokens).or_default();
            group.run_ids.insert(*run_id);
            if let Some(res) = results {
                group.evaluated += res.evaluated;
                group.truncated += res.truncated;
                for id in &res.truncated_ids {
                    if group.truncated_result_ids.len() < 12 {
                        group.truncated_result_ids.push(*id);
                    }
                }
                let scheduled = if meta.total_requests > 0 {
                    meta.total_requests
                } else {
                    res.total
                };
                group.scheduled += scheduled;
            } else if meta.total_requests > 0 {
                group.scheduled += meta.total_requests;
            }
        }
        let total_truncated: i64 = pair_budgets
            .values()
            .flat_map(|budgets| budgets.values())
            .map(|group| group.truncated)
            .sum();
        if total_truncated > 0 {
            let mut unpaired_truncated: Vec<(i64, i64)> = Vec::new();
            let mut unpaired_evidence_refs: Vec<String> = Vec::new();
            for (pairing, budget_map) in &pair_budgets {
                let budgets: Vec<(i64, &BudgetDiagAgg)> = budget_map
                    .iter()
                    .map(|(budget, group)| (*budget, group))
                    .collect();
                let mut emitted_paired = false;
                for (bi, (before_budget, before)) in budgets.iter().enumerate() {
                    if before.truncated == 0 {
                        continue;
                    }
                    let before_cov = coverage_pct(before.evaluated, before.scheduled);
                    let mut after_candidate: Option<(i64, f64, i64, i64)> = None;
                    for (budget, group) in budgets.iter().skip(bi + 1) {
                        let cov = coverage_pct(group.evaluated, group.scheduled);
                        let replace = match after_candidate {
                            None => true,
                            Some((best_budget, best_cov, _, _)) => {
                                cov > best_cov || (cov == best_cov && *budget > best_budget)
                            }
                        };
                        if replace {
                            after_candidate =
                                Some((*budget, cov, group.evaluated, group.scheduled));
                        }
                    }
                    let Some((after_budget, after_cov, after_eval, after_sched)) = after_candidate
                    else {
                        continue;
                    };
                    if after_cov <= before_cov {
                        continue;
                    }
                    let (benchmark_id, models_json, execution_mode, context_hash) = pairing;
                    let context_label = if context_hash.is_empty() {
                        "none"
                    } else {
                        context_hash.as_str()
                    };
                    let summary = format!(
                        "Paired Arena runs for benchmark #{} (models {}, execution_mode={}, context_hash={}) at max_output_tokens={} had {} truncated response(s) and evaluated {:.1}% of scheduled requests ({}/{}). The same pairing at max_output_tokens={} achieved {:.1}% evaluation coverage ({}/{}).",
                        benchmark_id,
                        models_json,
                        execution_mode,
                        context_label,
                        before_budget,
                        before.truncated,
                        before_cov,
                        before.evaluated,
                        before.scheduled,
                        after_budget,
                        after_cov,
                        after_eval,
                        after_sched
                    );
                    let recommendation = format!(
                        "Raise max_output_tokens from {} to at least {} so truncated responses stop dropping evaluation coverage.",
                        before_budget, after_budget
                    );
                    let mut evidence_refs: Vec<String> = Vec::new();
                    for (budget, group) in &budgets {
                        if *budget == *before_budget || *budget == after_budget {
                            for rid in &group.run_ids {
                                push_unique(&mut evidence_refs, format!("arena_run:{}", rid));
                            }
                            for rid in &group.truncated_result_ids {
                                push_unique(&mut evidence_refs, format!("arena_result:{}", rid));
                            }
                        }
                    }
                    diagnostics.push(DiagnosticItem {
                        category: "output_truncation".to_string(),
                        severity: "high".to_string(),
                        title: "Output token truncation lowers evaluation coverage".to_string(),
                        summary,
                        recommendation,
                        evidence_refs,
                    });
                    emitted_paired = true;
                    break;
                }
                if !emitted_paired {
                    for (budget, group) in &budgets {
                        if group.truncated == 0 {
                            continue;
                        }
                        unpaired_truncated.push((*budget, group.truncated));
                        for rid in &group.run_ids {
                            push_unique(&mut unpaired_evidence_refs, format!("arena_run:{}", rid));
                        }
                        for rid in &group.truncated_result_ids {
                            push_unique(
                                &mut unpaired_evidence_refs,
                                format!("arena_result:{}", rid),
                            );
                        }
                    }
                }
            }
            if !unpaired_truncated.is_empty() {
                unpaired_truncated.sort_unstable();
                let observations: Vec<String> = unpaired_truncated
                    .iter()
                    .map(|(budget, truncated)| {
                        format!(
                            "max_output_tokens={} ({} truncated response(s))",
                            budget, truncated
                        )
                    })
                    .collect();
                diagnostics.push(DiagnosticItem {
                    category: "output_truncation".to_string(),
                    severity: "medium".to_string(),
                    title: "Output token truncation detected without a paired budget baseline"
                        .to_string(),
                    summary: format!(
                        "Output truncation observed at {}. No paired higher-budget run exists on the same benchmark, model, execution mode, and context to measure recovery.",
                        observations.join(", ")
                    ),
                    recommendation: "Run a paired replay at a higher output budget on the same benchmark and model to measure recovery.".to_string(),
                    evidence_refs: unpaired_evidence_refs,
                });
            }
        }
    }

    // Load scoped events and tool calls once for the remaining categories.
    let events_by_session =
        load_scoped_events(conn, scope_pid, has_identity, "'tool_use','tool_result'")?;
    let tc_errors = load_scoped_tc_errors(conn, scope_pid, has_identity)?;
    let tool_uses = build_tool_uses(&events_by_session, "", &tc_errors);
    let mut redactor = LocalRedactor::new("");

    // 2. Repeated unchanged context reads.
    {
        let mut file_aggs: BTreeMap<String, DiagFileReadAgg> = BTreeMap::new();
        for tu in &tool_uses {
            let Some(display) = tu.file_display.as_deref() else {
                continue;
            };
            let Some(key) = tu.file_key.as_deref() else {
                continue;
            };
            let read = tu.is_read;
            let edit = tu.is_edit && !tu.is_error;
            if !read && !edit {
                continue;
            }
            let entry = file_aggs.entry(key.to_string()).or_default();
            if entry.display.is_empty() {
                entry.display = display.to_string();
            }
            if read {
                entry.read_sessions.insert(tu.session_id.clone());
                *entry
                    .read_by_session
                    .entry(tu.session_id.clone())
                    .or_insert(0) += 1;
                if entry.event_ids.len() < 8 {
                    entry.event_ids.push(tu.event_id);
                }
            }
            if edit {
                entry.edited_sessions.insert(tu.session_id.clone());
            }
        }
        struct QualFile {
            display: String,
            unchanged_sessions: BTreeSet<String>,
            unchanged_read_events: i64,
            event_ids: Vec<i64>,
        }
        let mut qualifying: Vec<QualFile> = Vec::new();
        for agg in file_aggs.values() {
            let unchanged_sessions: BTreeSet<String> = agg
                .read_sessions
                .iter()
                .filter(|sid| !agg.edited_sessions.contains(*sid))
                .cloned()
                .collect();
            if unchanged_sessions.len() < 3 {
                continue;
            }
            let unchanged_read_events: i64 = unchanged_sessions
                .iter()
                .map(|sid| agg.read_by_session.get(sid).copied().unwrap_or(0))
                .sum();
            qualifying.push(QualFile {
                display: agg.display.clone(),
                unchanged_sessions,
                unchanged_read_events,
                event_ids: agg.event_ids.clone(),
            });
        }
        if !qualifying.is_empty() {
            qualifying.sort_by(|a, b| {
                b.unchanged_sessions
                    .len()
                    .cmp(&a.unchanged_sessions.len())
                    .then_with(|| b.unchanged_read_events.cmp(&a.unchanged_read_events))
                    .then_with(|| a.display.cmp(&b.display))
            });
            let mut all_sessions: BTreeSet<String> = BTreeSet::new();
            let mut all_event_ids: Vec<i64> = Vec::new();
            for file in &qualifying {
                for sid in &file.unchanged_sessions {
                    all_sessions.insert(sid.clone());
                }
                for id in &file.event_ids {
                    if all_event_ids.len() < 16 && !all_event_ids.contains(id) {
                        all_event_ids.push(*id);
                    }
                }
            }
            let top: Vec<String> = qualifying
                .iter()
                .take(3)
                .map(|f| {
                    format!(
                        "`{}` ({} session(s))",
                        truncate_chars(&f.display, 80),
                        f.unchanged_sessions.len()
                    )
                })
                .collect();
            let file_count = qualifying.len();
            let session_count = all_sessions.len();
            diagnostics.push(DiagnosticItem {
                category: "repeated_context_reads".to_string(),
                severity: "medium".to_string(),
                title: "Files are re-read across many sessions without edits".to_string(),
                summary: format!(
                    "{} file(s) were read across >=3 sessions without intervening edits ({} unchanged-read session(s) total). Top files: {}.",
                    file_count,
                    session_count,
                    top.join(", ")
                ),
                recommendation: "Generate a compact repo map and AGENTS.md covering these central files so agents do not re-read unchanged context across sessions.".to_string(),
                evidence_refs: build_refs(&all_event_ids, &all_sessions, 16),
            });
        }
    }

    // 3. Recurring setup / dependency failures.
    {
        let mut canonical_map: BTreeMap<i64, i64> = BTreeMap::new();
        if has_identity {
            if let Ok(mut stmt) =
                conn.prepare("SELECT project_id, canonical_project_id FROM project_identity")
            {
                if let Ok(rows) =
                    stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
                {
                    for row in rows.flatten() {
                        canonical_map.insert(row.0, row.1);
                    }
                }
            }
        }
        let mut session_project: BTreeMap<String, i64> = BTreeMap::new();
        if let Ok(mut stmt) = conn.prepare("SELECT id, COALESCE(project_id,0) FROM sessions") {
            if let Ok(rows) =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            {
                for row in rows.flatten() {
                    session_project.insert(row.0, row.1);
                }
            }
        }
        let mut setup_aggs: BTreeMap<String, SetupFailureAgg> = BTreeMap::new();
        for evs in events_by_session.values() {
            for ev in evs {
                if ev.event_type != "tool_result" || !ev.is_error {
                    continue;
                }
                let Some(sig) = setup_failure_signature(&ev.content) else {
                    continue;
                };
                let sample =
                    redactor.redact(&truncate_chars(&collapse_whitespace(&ev.content), 180));
                let entry = setup_aggs.entry(sig.to_string()).or_default();
                if entry.sample.is_empty() {
                    entry.sample = sample;
                }
                entry.occurrences += 1;
                entry.sessions.insert(ev.session_id.clone());
                if let Some(pid) = session_project.get(&ev.session_id).copied() {
                    let canon = canonical_map.get(&pid).copied().unwrap_or(pid);
                    if canon > 0 {
                        entry.projects.insert(canon);
                    }
                }
                if entry.event_ids.len() < 12 {
                    entry.event_ids.push(ev.id);
                }
            }
        }
        if !setup_aggs.is_empty() {
            let total_occurrences: i64 = setup_aggs.values().map(|a| a.occurrences).sum();
            let mut all_sessions: BTreeSet<String> = BTreeSet::new();
            let mut all_projects: BTreeSet<i64> = BTreeSet::new();
            let mut all_event_ids: Vec<i64> = Vec::new();
            let mut samples: Vec<String> = Vec::new();
            for agg in setup_aggs.values() {
                for sid in &agg.sessions {
                    all_sessions.insert(sid.clone());
                }
                for pid in &agg.projects {
                    all_projects.insert(*pid);
                }
                for id in &agg.event_ids {
                    if all_event_ids.len() < 16 && !all_event_ids.contains(id) {
                        all_event_ids.push(*id);
                    }
                }
                if samples.is_empty() && !agg.sample.is_empty() {
                    samples.push(agg.sample.clone());
                }
            }
            if total_occurrences >= 2 && (all_sessions.len() >= 2 || all_projects.len() >= 2) {
                let mut breakdown: Vec<(String, i64)> = setup_aggs
                    .iter()
                    .map(|(sig, agg)| (sig.clone(), agg.occurrences))
                    .collect();
                breakdown.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                let breakdown_text: Vec<String> = breakdown
                    .iter()
                    .map(|(sig, count)| format!("{} ({})", sig, count))
                    .collect();
                let sample = redactor.redact(&samples.first().cloned().unwrap_or_default());
                diagnostics.push(DiagnosticItem {
                    category: "recurring_setup_failures".to_string(),
                    severity: if total_occurrences >= 3 { "high" } else { "medium" }.to_string(),
                    title: "Recurring setup or dependency failures".to_string(),
                    summary: format!(
                        "Setup or dependency failures recurred {} time(s) across {} session(s) and {} project(s): {}. Sample: {}",
                        total_occurrences,
                        all_sessions.len(),
                        all_projects.len(),
                        breakdown_text.join(", "),
                        sample
                    ),
                    recommendation: "Pre-install missing dependencies, verify PATH and permissions, and document bootstrap/setup commands in AGENTS.md or README so future sessions do not repeat setup errors.".to_string(),
                    evidence_refs: build_refs(&all_event_ids, &all_sessions, 16),
                });
            }
        }
    }

    // 4. Verification command friction and repeated edit mismatches.
    {
        let mut cmd_aggs: BTreeMap<String, FrictionCommandAgg> = BTreeMap::new();
        for tu in &tool_uses {
            if !tu.is_shell {
                continue;
            }
            let Some(cmd) = tu.command.as_deref() else {
                continue;
            };
            let normalized = collapse_whitespace(cmd);
            if !is_verification_friction_command(&normalized) {
                continue;
            }
            let key = normalized.to_ascii_lowercase();
            let entry = cmd_aggs.entry(key).or_default();
            if entry.display.is_empty() {
                entry.display = truncate_chars(&normalized, 120);
            }
            if tu.is_error {
                entry.failure += 1;
            } else {
                entry.success += 1;
            }
            entry.sessions.insert(tu.session_id.clone());
            if entry.event_ids.len() < 12 {
                entry.event_ids.push(tu.event_id);
            }
        }
        let mut high_failure_cmds: Vec<&FrictionCommandAgg> =
            cmd_aggs.values().filter(|agg| agg.failure >= 3).collect();
        high_failure_cmds.sort_by(|a, b| {
            b.failure
                .cmp(&a.failure)
                .then_with(|| a.display.cmp(&b.display))
        });

        let mut edit_mismatch_count: i64 = 0;
        let mut edit_mismatch_sessions: BTreeSet<String> = BTreeSet::new();
        let mut edit_mismatch_events: Vec<i64> = Vec::new();
        for evs in events_by_session.values() {
            for ev in evs {
                if ev.event_type == "tool_result"
                    && ev.is_error
                    && is_edit_mismatch_content(&ev.content)
                {
                    edit_mismatch_count += 1;
                    edit_mismatch_sessions.insert(ev.session_id.clone());
                    if edit_mismatch_events.len() < 12 {
                        edit_mismatch_events.push(ev.id);
                    }
                }
            }
        }

        let mut parts: Vec<String> = Vec::new();
        let mut evidence_refs: Vec<String> = Vec::new();
        let mut high_severity = false;
        if !high_failure_cmds.is_empty() {
            let mut cmd_texts: Vec<String> = Vec::new();
            for agg in &high_failure_cmds {
                cmd_texts.push(format!(
                    "`{}` ({} failure(s), {} pass(es))",
                    agg.display, agg.failure, agg.success
                ));
                for id in &agg.event_ids {
                    push_unique(&mut evidence_refs, format!("event:{}", id));
                }
                for sid in &agg.sessions {
                    push_unique(&mut evidence_refs, format!("session:{}", sid));
                }
            }
            high_severity = high_failure_cmds.iter().any(|a| a.failure >= 3);
            parts.push(format!(
                "Verification commands failed repeatedly: {}",
                cmd_texts.join(", ")
            ));
        }
        if edit_mismatch_count >= 2 {
            parts.push(format!(
                "Edit mismatch / string-not-found errors occurred {} time(s) across {} session(s)",
                edit_mismatch_count,
                edit_mismatch_sessions.len()
            ));
            for id in &edit_mismatch_events {
                push_unique(&mut evidence_refs, format!("event:{}", id));
            }
            for sid in &edit_mismatch_sessions {
                push_unique(&mut evidence_refs, format!("session:{}", sid));
            }
        }
        if !parts.is_empty() {
            evidence_refs.truncate(16);
            diagnostics.push(DiagnosticItem {
                category: "verification_friction".to_string(),
                severity: if high_severity || edit_mismatch_count >= 3 {
                    "high"
                } else {
                    "medium"
                }
                .to_string(),
                title: "Verification command friction".to_string(),
                summary: format!("{}.", parts.join("; ")),
                recommendation: "Fix the failing verification path first, re-read target files before editing, and record the exact working verification command and prerequisites in AGENTS.md.".to_string(),
                evidence_refs,
            });
        }
    }

    let summary = if diagnostics.is_empty() {
        "No configuration diagnostics detected.".to_string()
    } else {
        let high = diagnostics.iter().filter(|d| d.severity == "high").count();
        let categories: Vec<String> = diagnostics.iter().map(|d| d.category.clone()).collect();
        format!(
            "{} diagnostic(s) detected ({} high severity): {}.",
            diagnostics.len(),
            high,
            categories.join(", ")
        )
    };

    Ok(DiagnosticsReport {
        generated_at,
        project_id,
        diagnostics,
        summary,
    })
}

// ---------------------------------------------------------------------------
// Abandoned work recovery
// ---------------------------------------------------------------------------

pub fn list_abandoned_work(
    conn: &Connection,
    project_id: Option<i64>,
) -> Result<Vec<AbandonedWorkItem>> {
    let has_identity = crate::adapters::table_exists(conn, "project_identity")?;
    let scope_pid = match project_id {
        Some(pid) => Some(canonical_project_id(conn, pid)?),
        None => None,
    };
    let scope = optional_scope_clause("s", has_identity);

    let mut identity: BTreeMap<i64, i64> = BTreeMap::new();
    if has_identity {
        let mut stmt =
            conn.prepare("SELECT project_id, canonical_project_id FROM project_identity")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (pid, cid) = row?;
            identity.insert(pid, cid);
        }
    }
    let mut projects_meta: BTreeMap<i64, (String, String)> = BTreeMap::new();
    {
        let mut stmt = conn.prepare("SELECT id, name, root_path FROM projects")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (id, name, root) = row?;
            projects_meta.insert(id, (name, root));
        }
    }

    let mut sessions: Vec<SessionMeta> = Vec::new();
    {
        let sql = format!(
            "SELECT s.id, s.source_name, s.title, s.primary_model, s.started_at, s.ended_at,
                    COALESCE(s.user_turns,0), COALESCE(s.assistant_turns,0), s.project_id
             FROM sessions s
             WHERE {scope}
             ORDER BY COALESCE(s.ended_at, s.started_at, '') DESC, s.id DESC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![scope_pid], |r| {
            Ok(SessionMeta {
                id: r.get(0)?,
                source_name: r.get(1)?,
                title: r.get(2)?,
                primary_model: r.get(3)?,
                started_at: r.get(4)?,
                ended_at: r.get(5)?,
                user_turns: r.get(6)?,
                assistant_turns: r.get(7)?,
                project_id: r.get(8)?,
            })
        })?;
        for row in rows {
            sessions.push(row?);
        }
    }

    let events_by_session = load_scoped_events(
        conn,
        scope_pid,
        has_identity,
        "'tool_use','tool_result','message'",
    )?;
    let tc_errors = load_scoped_tc_errors(conn, scope_pid, has_identity)?;
    let event_meta = load_scoped_event_meta(conn, scope_pid, has_identity)?;
    let interruptions_by_session = load_scoped_interruptions(conn, scope_pid, has_identity)?;
    let tool_uses = build_tool_uses(&events_by_session, "", &tc_errors);
    let mut items: Vec<AbandonedWorkItem> = Vec::new();

    for s in &sessions {
        let evs = events_by_session
            .get(&s.id)
            .map(|v| v.as_slice())
            .unwrap_or(&[]);
        let last = evs.last();
        let mut last_active: Option<String> = None;
        update_max_ts(&mut last_active, s.ended_at.as_deref());
        update_max_ts(&mut last_active, s.started_at.as_deref());
        for ev in evs {
            update_max_ts(&mut last_active, ev.timestamp.as_deref());
        }
        let last_active_str = last_active.clone().unwrap_or_else(|| "unknown".to_string());

        let mut is_interrupted = interruptions_by_session.get(&s.id).copied().unwrap_or(0) > 0;
        if !is_interrupted {
            for ev in evs {
                let lower = ev.content.to_ascii_lowercase();
                if lower.contains("[request interrupted") || lower.contains("usage limit") {
                    is_interrupted = true;
                    break;
                }
                if let Some(meta) = event_meta.get(&ev.id) {
                    if meta.intent == "interruption" {
                        is_interrupted = true;
                        break;
                    }
                }
            }
        }

        let session_tus: Vec<&ToolUseInfo> = tool_uses
            .iter()
            .filter(|tu| tu.session_id.as_str() == s.id.as_str())
            .collect();
        let last_error_seq = evs.iter().filter(|e| e.is_error).map(|e| e.seq).max();
        let last_pass_verify_seq = session_tus
            .iter()
            .filter(|tu| {
                tu.is_shell
                    && !tu.is_error
                    && tu
                        .command
                        .as_deref()
                        .map(is_verification_command)
                        .unwrap_or(false)
            })
            .map(|tu| tu.seq)
            .max();
        let last_event_error = last
            .map(|e| e.is_error || (e.event_type == "tool_result" && e.is_error))
            .unwrap_or(false);
        let trailing_error = last_error_seq
            .map(|err_seq| err_seq > last_pass_verify_seq.unwrap_or(0) && last_event_error)
            .unwrap_or(false);

        let is_multi_turn = s.user_turns + s.assistant_turns >= 3;
        let last_dt = last_active.as_deref().and_then(parse_ts);
        let old_enough = last_dt
            .map(|dt| Utc::now().signed_duration_since(dt) > chrono::Duration::days(3))
            .unwrap_or(false);
        let ended_with_pass = last
            .map(|e| {
                !e.is_error && e.event_type == "tool_result" && last_pass_verify_seq == Some(e.seq)
            })
            .unwrap_or(false);
        let stalled = is_multi_turn && old_enough && !ended_with_pass;

        if !(is_interrupted || trailing_error || stalled) {
            continue;
        }

        let (pid, pname, proot) = match s.project_id {
            Some(raw_pid) => {
                let canon = identity.get(&raw_pid).copied().unwrap_or(raw_pid);
                let meta = projects_meta
                    .get(&canon)
                    .or_else(|| projects_meta.get(&raw_pid));
                match meta {
                    Some((name, root)) => (canon, name.to_string(), Some(root.to_string())),
                    None => (canon, "Unassigned".to_string(), None),
                }
            }
            None => (0, "Unassigned".to_string(), None),
        };
        let mut redactor = LocalRedactor::new(proot.as_deref().unwrap_or(""));

        let objective_raw = session_objective_text(s, evs, &event_meta);
        let objective = redactor.redact(&truncate_chars(&objective_raw, 300));

        let mut blocker_map: BTreeMap<String, (i64, String)> = BTreeMap::new();
        let mut matched_ids: BTreeSet<i64> = BTreeSet::new();
        for tu in &session_tus {
            if let Some(rid) = tu.result_event_id {
                matched_ids.insert(rid);
            }
            if !tu.is_error {
                continue;
            }
            let raw_content = tu.result_content.as_deref().unwrap_or(&tu.content);
            let content = if raw_content.trim().is_empty() {
                tu.tool_name.as_str()
            } else {
                raw_content
            };
            let sig = classify_error_signature(content);
            let clean_content = clean_tool_error_message(content);
            let sample =
                redactor.redact(&truncate_chars(&collapse_whitespace(&clean_content), 140));
            let entry = blocker_map.entry(sig).or_insert((0, sample));
            entry.0 += 1;
        }
        for ev in evs {
            if ev.event_type == "tool_result" && ev.is_error && !matched_ids.contains(&ev.id) {
                let sig = classify_error_signature(&ev.content);
                let clean_content = clean_tool_error_message(&ev.content);
                let sample =
                    redactor.redact(&truncate_chars(&collapse_whitespace(&clean_content), 140));
                let entry = blocker_map.entry(sig).or_insert((0, sample));
                entry.0 += 1;
            }
        }
        let mut observed_blockers: Vec<String> = blocker_map
            .into_iter()
            .map(|(sig, (count, sample))| format!("{} ({}x): {}", sig, count, sample))
            .collect();
        observed_blockers.truncate(5);

        let mut refs: Vec<String> = vec![format!("session:{}", s.id)];
        for ev in evs.iter().rev().take(3) {
            push_unique(&mut refs, format!("event:{}", ev.id));
        }
        for tu in session_tus.iter().filter(|tu| tu.is_error).take(3) {
            let id = tu.result_event_id.unwrap_or(tu.event_id);
            push_unique(&mut refs, format!("event:{}", id));
        }
        refs.truncate(10);

        let repo_exists_on_disk = proot
            .as_deref()
            .filter(|r| !r.trim().is_empty())
            .map(|r| crate::wsl::is_dir(Path::new(r)));

        let mut files: Vec<String> = Vec::new();
        for tu in &session_tus {
            if tu.is_edit && !tu.is_error {
                if let Some(f) = tu.file_display.as_deref() {
                    let f = redactor.redact(&truncate_chars(f, 120));
                    if !files.contains(&f) {
                        files.push(f);
                    }
                }
            }
            if files.len() >= 3 {
                break;
            }
        }
        let verify_cmd = session_tus
            .iter()
            .filter(|tu| {
                tu.is_shell
                    && !tu.is_error
                    && tu
                        .command
                        .as_deref()
                        .map(is_verification_command)
                        .unwrap_or(false)
            })
            .filter_map(|tu| tu.command.as_deref())
            .next()
            .map(|c| redactor.redact(&truncate_chars(&collapse_whitespace(c), 100)));
        let files_text = if files.is_empty() {
            "the relevant files".to_string()
        } else {
            files.join(", ")
        };
        let verify_text = verify_cmd
            .as_deref()
            .map(|c| format!("`{}`", c))
            .unwrap_or_else(|| "the project's verification command".to_string());
        let blocker_sig = observed_blockers
            .first()
            .map(|s| s.split(" (").next().unwrap_or(s).to_string());
        let plan_raw = if repo_exists_on_disk == Some(false) {
            format!(
                "Restore or re-clone the repository at its original path, then re-read the objective and resume: {}",
                truncate_chars(&objective, 140)
            )
        } else if let Some(sig) = blocker_sig.as_deref() {
            format!(
                "Resolve the recorded blocker ({}) first, then re-read {} and re-run {}.",
                sig, files_text, verify_text
            )
        } else if is_interrupted {
            format!(
                "Review the last objective and {}, then continue from the interruption point and run {}.",
                files_text, verify_text
            )
        } else {
            format!(
                "Inspect {} and the last objective, confirm the current state, then run {}.",
                files_text, verify_text
            )
        };
        let suggested_restart_plan =
            redactor.redact(&truncate_chars(&collapse_whitespace(&plan_raw), 400));

        items.push(AbandonedWorkItem {
            project_id: pid,
            project_name: pname,
            session_id: s.id.clone(),
            last_active_at: last_active_str,
            objective,
            observed_blockers,
            repo_exists_on_disk,
            suggested_restart_plan,
            evidence_refs: refs,
        });
    }

    items.sort_by(|a, b| {
        ts_sort_key(Some(&b.last_active_at))
            .cmp(&ts_sort_key(Some(&a.last_active_at)))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    items.truncate(100);
    Ok(items)
}

// ---------------------------------------------------------------------------
// Axum routes
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize, Default)]
struct HandoffRequest {
    #[serde(default)]
    budget: Option<String>,
    #[serde(default)]
    task: Option<String>,
    #[serde(default)]
    source_session_id: Option<String>,
    #[serde(default)]
    relevant_paths: Vec<String>,
    #[serde(default)]
    include_stale: bool,
}

#[derive(Debug, Deserialize)]
struct DiagnosticsQuery {
    project_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct AbandonedWorkQuery {
    project_id: Option<i64>,
}

pub fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/projects/{id}/intelligence",
            get(api_project_intelligence),
        )
        .route("/api/projects/{id}/handoff", post(api_project_handoff))
        .route("/api/diagnostics", get(api_diagnostics))
        .route("/api/abandoned-work", get(api_abandoned_work))
}

fn api_error_response(status: StatusCode, message: impl Into<String>) -> axum::response::Response {
    let message: String = message.into();
    (status, Json(serde_json::json!({ "error": message }))).into_response()
}

fn anyhow_status(message: &str) -> StatusCode {
    if message.to_ascii_lowercase().contains("not found") {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    }
}

async fn api_project_intelligence(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<i64>,
) -> impl IntoResponse {
    match crate::server::run_read_only(state.db.clone(), move |conn| {
        get_project_intelligence(conn, id)
    })
    .await
    {
        Ok(Some(intel)) => (StatusCode::OK, Json(intel)).into_response(),
        Ok(None) => api_error_response(StatusCode::NOT_FOUND, "project not found"),
        Err(e) => api_error_response(anyhow_status(&e), e),
    }
}

async fn api_project_handoff(
    State(state): State<Arc<AppState>>,
    AxumPath(id): AxumPath<i64>,
    body: Bytes,
) -> impl IntoResponse {
    let req = if body.iter().all(|b| b.is_ascii_whitespace()) {
        HandoffRequest::default()
    } else {
        match serde_json::from_slice::<HandoffRequest>(&body) {
            Ok(req) => req,
            Err(e) => {
                return api_error_response(
                    StatusCode::BAD_REQUEST,
                    format!("invalid request body: {e}"),
                );
            }
        }
    };
    let budget_raw = req.budget.clone().unwrap_or_else(|| "standard".to_string());
    let task = req
        .task
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    let source_session_id = req
        .source_session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let task_aware = task.is_some()
        || source_session_id.is_some()
        || req.include_stale
        || !req.relevant_paths.is_empty();
    if task_aware {
        let query = crate::context_retrieval::ContextQuery {
            project_id: id,
            task,
            source_session_id,
            relevant_paths: req.relevant_paths.clone(),
            branch: None,
            budget: crate::context_retrieval::ContextBudget::from_str_lossy(&budget_raw),
            include_stale: req.include_stale,
            project_root: None,
        };
        match crate::server::run_read_only(state.db.clone(), move |conn| {
            crate::context_retrieval::assemble_task_handoff(conn, &query)
        })
        .await
        {
            Ok(handoff) => (StatusCode::OK, Json(handoff)).into_response(),
            Err(e) => api_error_response(anyhow_status(&e), e),
        }
    } else {
        let budget = HandoffBudget::from_str_lossy(&budget_raw);
        match crate::server::run_read_only(state.db.clone(), move |conn| {
            generate_project_handoff(conn, id, budget, None)
        })
        .await
        {
            Ok(handoff) => (StatusCode::OK, Json(handoff)).into_response(),
            Err(e) => api_error_response(anyhow_status(&e), e),
        }
    }
}

async fn api_diagnostics(
    State(state): State<Arc<AppState>>,
    uri: axum::http::Uri,
    Query(query): Query<DiagnosticsQuery>,
) -> impl IntoResponse {
    let project_id = query.project_id;
    match crate::reports::respond(&state, &uri, "", move |conn, maker, key| {
        maker.report(conn, key, || compute_config_diagnostics(conn, project_id))
    })
    .await
    {
        Ok(response) => response,
        Err(e) => api_error_response(anyhow_status(&e), e),
    }
}

async fn api_abandoned_work(
    State(state): State<Arc<AppState>>,
    Query(query): Query<AbandonedWorkQuery>,
) -> impl IntoResponse {
    let project_id = query.project_id;
    match crate::server::run_read_only(state.db.clone(), move |conn| {
        list_abandoned_work(conn, project_id)
    })
    .await
    {
        Ok(items) => (StatusCode::OK, Json(items)).into_response(),
        Err(e) => api_error_response(anyhow_status(&e), e),
    }
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db() -> Connection {
        let conn = Connection::open_in_memory().expect("open memory db");
        for sql in [
            include_str!("../migrations/001_initial.sql"),
            include_str!("../migrations/002_analytics.sql"),
            include_str!("../migrations/003_analytics_indexes.sql"),
            include_str!("../migrations/004_telemetry_integrity.sql"),
            include_str!("../migrations/005_semantic_intelligence.sql"),
            include_str!("../migrations/006_optimizer_artifacts.sql"),
            include_str!("../migrations/007_benchmarks_arena.sql"),
            include_str!("../migrations/008_environments_lab.sql"),
            include_str!("../migrations/009_context_ab.sql"),
            include_str!("../migrations/010_executable_benchmarks.sql"),
            include_str!("../migrations/011_perf_indexes.sql"),
        ] {
            conn.execute_batch(sql).expect("apply schema");
        }
        conn
    }

    fn insert_project(conn: &Connection, id: i64, name: &str, root: &str) {
        conn.execute(
            "INSERT INTO projects (id, name, root_path, created_at, updated_at)
             VALUES (?1, ?2, ?3, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            params![id, name, root],
        )
        .unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_session(
        conn: &Connection,
        id: &str,
        project_id: Option<i64>,
        source: &str,
        started: &str,
        ended: &str,
        user_turns: i64,
        assistant_turns: i64,
    ) {
        conn.execute(
            "INSERT INTO sessions (
                id, source_name, project_id, title, cwd, primary_model, started_at, ended_at,
                user_turns, assistant_turns, tool_call_count, error_signals
             ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, ?6, ?7, ?8, ?9, 0, 0)",
            params![
                id,
                source,
                project_id,
                format!("Session {id}"),
                "gpt-5",
                started,
                ended,
                user_turns,
                assistant_turns
            ],
        )
        .unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_event(
        conn: &Connection,
        session_id: &str,
        seq: i64,
        timestamp: &str,
        role: &str,
        event_type: &str,
        content: &str,
        tool_name: Option<&str>,
        is_error: bool,
    ) -> i64 {
        conn.execute(
            "INSERT INTO events (
                session_id, seq, timestamp, role, event_type, model, content, tool_name, is_error
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'gpt-5', ?6, ?7, ?8)",
            params![
                session_id,
                seq,
                timestamp,
                role,
                event_type,
                content,
                tool_name,
                if is_error { 1 } else { 0 }
            ],
        )
        .unwrap();
        conn.last_insert_rowid()
    }

    fn insert_tool_call(
        conn: &Connection,
        session_id: &str,
        event_seq: i64,
        tool_name: &str,
        is_error: bool,
    ) {
        conn.execute(
            "INSERT INTO tool_calls (session_id, event_seq, tool_name, is_error, timestamp)
             VALUES (?1, ?2, ?3, ?4, '2026-01-01T00:00:00Z')",
            params![
                session_id,
                event_seq,
                tool_name,
                if is_error { 1 } else { 0 }
            ],
        )
        .unwrap();
    }

    #[test]
    fn resolve_project_for_cwd_exact_and_nested_subdirectories() {
        let conn = test_db();
        insert_project(&conn, 1, "repo", "C:\\Work\\Repo");
        insert_project(&conn, 2, "subrepo", "C:\\Work\\Repo\\subproject");

        assert_eq!(
            resolve_project_for_cwd(&conn, Path::new("C:\\Work\\Repo")).unwrap(),
            Some(1)
        );
        assert_eq!(
            resolve_project_for_cwd(&conn, Path::new("C:/Work/Repo/")).unwrap(),
            Some(1)
        );
        assert_eq!(
            resolve_project_for_cwd(&conn, Path::new("\\\\?\\C:\\Work\\Repo\\src\\nested"))
                .unwrap(),
            Some(1)
        );
        assert_eq!(
            resolve_project_for_cwd(&conn, Path::new("C:\\Work\\Repo\\subproject\\src")).unwrap(),
            Some(2)
        );
        assert_eq!(
            resolve_project_for_cwd(&conn, Path::new("C:\\Work\\Other")).unwrap(),
            None
        );

        conn.execute(
            "INSERT INTO project_path_aliases (
                alias_path, project_id, canonical_project_id, alias_reason, created_at
             ) VALUES ('C:/Work/Repo/.claude/worktrees/wt1', 1, 1, 'worktree', '2026-01-01')",
            [],
        )
        .unwrap();
        assert_eq!(
            resolve_project_for_cwd(
                &conn,
                Path::new("C:\\Work\\Repo\\.claude\\worktrees\\wt1\\src")
            )
            .unwrap(),
            Some(1)
        );
    }

    #[test]
    fn intelligence_extracts_commands_files_blockers_and_objective() {
        let conn = test_db();
        insert_project(&conn, 1, "parser", "/tmp/palinex-test-parser");
        insert_session(
            &conn,
            "s1",
            Some(1),
            "claude_code",
            "2026-01-01T10:00:00Z",
            "2026-01-01T10:05:00Z",
            2,
            3,
        );
        insert_session(
            &conn,
            "s2",
            Some(1),
            "opencode",
            "2026-01-02T10:00:00Z",
            "2026-01-02T10:05:00Z",
            1,
            2,
        );

        insert_event(
            &conn,
            "s1",
            1,
            "2026-01-01T10:00:00Z",
            "user",
            "message",
            "Fix the parser and add regression tests",
            None,
            false,
        );
        insert_event(
            &conn,
            "s1",
            2,
            "2026-01-01T10:00:10Z",
            "assistant",
            "tool_use",
            r#"{"file_path":"src/lib.rs"}"#,
            Some("Read"),
            false,
        );
        insert_tool_call(&conn, "s1", 2, "Read", false);
        insert_event(
            &conn,
            "s1",
            3,
            "2026-01-01T10:00:11Z",
            "tool",
            "tool_result",
            "Read 100 lines",
            Some("Read"),
            false,
        );
        insert_event(
            &conn,
            "s1",
            4,
            "2026-01-01T10:00:20Z",
            "assistant",
            "tool_use",
            r#"{"command":"cargo test"}"#,
            Some("Bash"),
            false,
        );
        insert_tool_call(&conn, "s1", 4, "Bash", false);
        insert_event(
            &conn,
            "s1",
            5,
            "2026-01-01T10:00:21Z",
            "tool",
            "tool_result",
            "test result: ok",
            Some("Bash"),
            false,
        );
        insert_event(
            &conn,
            "s1",
            6,
            "2026-01-01T10:00:30Z",
            "assistant",
            "tool_use",
            r#"{"file_path":"src/lib.rs","old_string":"a","new_string":"b"}"#,
            Some("Edit"),
            false,
        );
        insert_tool_call(&conn, "s1", 6, "Edit", false);
        insert_event(
            &conn,
            "s1",
            7,
            "2026-01-01T10:00:31Z",
            "tool",
            "tool_result",
            "Updated src/lib.rs",
            Some("Edit"),
            false,
        );
        insert_event(
            &conn,
            "s1",
            8,
            "2026-01-01T10:00:40Z",
            "assistant",
            "tool_use",
            r#"{"command":"cargo test"}"#,
            Some("Bash"),
            false,
        );
        insert_tool_call(&conn, "s1", 8, "Bash", true);
        insert_event(
            &conn,
            "s1",
            9,
            "2026-01-01T10:00:41Z",
            "tool",
            "tool_result",
            "test failed: assertion failed",
            Some("Bash"),
            true,
        );
        insert_event(
            &conn,
            "s1",
            10,
            "2026-01-01T10:00:50Z",
            "assistant",
            "tool_use",
            r#"{"file_path":"src/lib.rs"}"#,
            Some("Read"),
            false,
        );
        insert_event(
            &conn,
            "s1",
            11,
            "2026-01-01T10:00:51Z",
            "tool",
            "tool_result",
            "Read lines",
            Some("Read"),
            false,
        );
        insert_event(
            &conn,
            "s1",
            12,
            "2026-01-01T10:00:55Z",
            "assistant",
            "tool_use",
            r#"{"file_path":"src/lib.rs"}"#,
            Some("Read"),
            false,
        );
        insert_event(
            &conn,
            "s1",
            13,
            "2026-01-01T10:00:56Z",
            "tool",
            "tool_result",
            "Read lines again",
            Some("Read"),
            false,
        );

        insert_event(
            &conn,
            "s2",
            1,
            "2026-01-02T10:00:00Z",
            "user",
            "message",
            "Fix parser again and keep API stable",
            None,
            false,
        );
        insert_event(
            &conn,
            "s2",
            2,
            "2026-01-02T10:00:10Z",
            "assistant",
            "tool_use",
            r#"{"command":"cargo test"}"#,
            Some("Bash"),
            false,
        );
        insert_tool_call(&conn, "s2", 2, "Bash", true);
        insert_event(
            &conn,
            "s2",
            3,
            "2026-01-02T10:00:11Z",
            "tool",
            "tool_result",
            "test failed: assertion failed",
            Some("Bash"),
            true,
        );
        insert_event(
            &conn,
            "s2",
            4,
            "2026-01-02T10:00:20Z",
            "assistant",
            "tool_use",
            r#"{"file_path":"src/lib.rs"}"#,
            Some("Read"),
            false,
        );
        insert_event(
            &conn,
            "s2",
            5,
            "2026-01-02T10:00:21Z",
            "tool",
            "tool_result",
            "Read file",
            Some("Read"),
            false,
        );
        insert_event(
            &conn,
            "s2",
            6,
            "2026-01-02T10:00:30Z",
            "assistant",
            "tool_use",
            r#"{"file_path":"src/lib.rs","old_string":"x","new_string":"y"}"#,
            Some("Edit"),
            false,
        );
        insert_event(
            &conn,
            "s2",
            7,
            "2026-01-02T10:00:31Z",
            "tool",
            "tool_result",
            "Updated src/lib.rs",
            Some("Edit"),
            false,
        );
        insert_event(
            &conn,
            "s2",
            8,
            "2026-01-02T10:00:40Z",
            "tool",
            "tool_result",
            "test failed: assertion failed",
            Some("Bash"),
            true,
        );

        let intel = get_project_intelligence(&conn, 1).unwrap().unwrap();
        assert_eq!(intel.project_id, 1);
        assert_eq!(intel.name, "parser");
        assert_eq!(intel.session_count, 2);
        assert!(intel.active_sources.contains(&"claude_code".to_string()));
        assert!(intel.active_sources.contains(&"opencode".to_string()));
        assert!(intel.active_models.contains(&"gpt-5".to_string()));
        assert!(intel
            .last_objective
            .as_deref()
            .unwrap_or("")
            .contains("Fix parser again"));
        assert_eq!(intel.last_session_id.as_deref(), Some("s2"));

        let cargo = intel
            .verified_commands
            .iter()
            .find(|c| c.command == "cargo test")
            .expect("cargo test verified command");
        assert_eq!(cargo.success_count, 1);
        assert_eq!(cargo.failure_count, 2);
        assert!(!cargo.evidence_refs.is_empty());

        let lib = intel
            .central_files
            .iter()
            .find(|f| f.path == "src/lib.rs")
            .expect("src/lib.rs hotspot");
        assert_eq!(lib.read_count, 4);
        assert_eq!(lib.edit_count, 2);
        assert_eq!(lib.session_count, 2);
        assert_eq!(lib.repeated_read_sessions, 1);

        let blocker = intel
            .known_blockers
            .iter()
            .find(|b| b.signature == "Test failure")
            .expect("test failure blocker");
        assert_eq!(blocker.occurrences, 3);
        assert_eq!(blocker.session_count, 2);
        assert!(!blocker.evidence_refs.is_empty());

        assert!(!intel.unresolved_work.is_empty());
        assert!(intel
            .unresolved_work
            .iter()
            .any(|u| u.contains("Trailing error")));

        let summary = intel.format_cli_summary();
        assert!(summary.contains("Project: parser"));
        assert!(summary.contains("Verified commands"));
    }

    #[test]
    fn handoff_budgets_redaction_confirmation_and_stale_warning() {
        let conn = test_db();
        let tmp = std::env::temp_dir().join(format!(
            "palinex_project_intel_handoff_{}_{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(tmp.join("src")).unwrap();
        for i in 0..8 {
            std::fs::write(
                tmp.join("src").join(format!("file_{i}.rs")),
                format!("pub fn f{i}() {{}}\n"),
            )
            .unwrap();
        }
        let root = tmp.to_string_lossy().to_string();
        insert_project(&conn, 1, "handoff-project", &root);

        for (idx, sid) in ["s1", "s2", "s3"].iter().enumerate() {
            let day = idx + 1;
            let started = format!("2020-01-0{day}T10:00:00Z");
            let ended = format!("2020-01-0{day}T11:00:00Z");
            insert_session(&conn, sid, Some(1), "claude_code", &started, &ended, 2, 3);
            let mut seq = 1i64;
            let user_text = if idx == 0 {
                "Update src/file_0.rs with key sk-1234567890abcdefghij and contact dev@example.com; do not add new dependencies and keep the public API stable."
            } else if idx == 1 {
                "Continue updating src/file_1.rs and src/file_2.rs; never skip tests and preserve backwards compatibility."
            } else {
                "Fix src/file_3.rs with key sk-1234567890abcdefghij and contact dev@example.com; avoid new external dependencies and keep helper functions pure."
            };
            insert_event(
                &conn, sid, seq, &started, "user", "message", user_text, None, false,
            );
            seq += 1;

            for i in 0..8 {
                let file = format!("src/file_{i}.rs");
                let content = format!(r#"{{"file_path":"{file}"}}"#);
                insert_event(
                    &conn,
                    sid,
                    seq,
                    &started,
                    "assistant",
                    "tool_use",
                    &content,
                    Some("Read"),
                    false,
                );
                seq += 1;
                insert_event(
                    &conn,
                    sid,
                    seq,
                    &started,
                    "tool",
                    "tool_result",
                    "Read file",
                    Some("Read"),
                    false,
                );
                seq += 1;
                if idx == 0 || i < 4 {
                    let edit = format!(
                        r#"{{"file_path":"{file}","old_string":"old","new_string":"new"}}"#
                    );
                    insert_event(
                        &conn,
                        sid,
                        seq,
                        &started,
                        "assistant",
                        "tool_use",
                        &edit,
                        Some("Edit"),
                        false,
                    );
                    seq += 1;
                    insert_event(
                        &conn,
                        sid,
                        seq,
                        &started,
                        "tool",
                        "tool_result",
                        "Updated file",
                        Some("Edit"),
                        false,
                    );
                    seq += 1;
                }
            }
            for (cmd, err, result) in [
                ("cargo test", false, "test result: ok"),
                ("cargo test", true, "test failed: assertion failed"),
                ("cargo build", false, "Finished build"),
                ("npm test", true, "test failed: assertion failed"),
                ("cargo clippy", false, "Finished clippy"),
            ] {
                let content = format!(r#"{{"command":"{cmd}"}}"#);
                insert_event(
                    &conn,
                    sid,
                    seq,
                    &started,
                    "assistant",
                    "tool_use",
                    &content,
                    Some("Bash"),
                    false,
                );
                seq += 1;
                insert_event(
                    &conn,
                    sid,
                    seq,
                    &started,
                    "tool",
                    "tool_result",
                    result,
                    Some("Bash"),
                    err,
                );
                seq += 1;
            }
            insert_event(
                &conn,
                sid,
                seq,
                &started,
                "assistant",
                "message",
                "I will update src/file_2.rs to add retries and then run the tests.",
                None,
                false,
            );
            seq += 1;
            if idx == 0 {
                insert_event(
                    &conn,
                    sid,
                    seq,
                    &started,
                    "assistant",
                    "tool_use",
                    r#"{"command":"git commit -m \"save work\""}"#,
                    Some("Bash"),
                    false,
                );
                seq += 1;
                insert_event(
                    &conn,
                    sid,
                    seq,
                    &started,
                    "tool",
                    "tool_result",
                    "committed",
                    Some("Bash"),
                    false,
                );
            }
        }

        let compact = generate_project_handoff(&conn, 1, HandoffBudget::Compact, None).unwrap();
        let standard = generate_project_handoff(&conn, 1, HandoffBudget::Standard, None).unwrap();
        let detailed = generate_project_handoff(&conn, 1, HandoffBudget::Detailed, None).unwrap();

        assert!(
            compact.markdown.chars().count() < standard.markdown.chars().count(),
            "compact {} should be smaller than standard {}",
            compact.markdown.chars().count(),
            standard.markdown.chars().count()
        );
        assert!(
            standard.markdown.chars().count() < detailed.markdown.chars().count(),
            "standard {} should be smaller than detailed {}",
            standard.markdown.chars().count(),
            detailed.markdown.chars().count()
        );
        assert!(compact.estimated_tokens <= 400);
        assert!(standard.estimated_tokens <= 1_000);
        assert!(detailed.estimated_tokens <= 2_200);
        assert!(detailed.markdown.chars().count() <= 8_800);

        for handoff in [&compact, &standard, &detailed] {
            assert!(!handoff.markdown.contains("sk-1234567890abcdefghij"));
            assert!(!handoff.markdown.contains("dev@example.com"));
            assert!(!handoff
                .current_objective
                .contains("sk-1234567890abcdefghij"));
            assert!(
                handoff
                    .decisions_and_constraints
                    .iter()
                    .all(|d| !d.contains("dev@example.com")),
                "decisions must be redacted"
            );
            assert!(handoff.changes_made.iter().any(|c| c.confirmed));
            assert!(handoff.changes_made.iter().any(|c| !c.confirmed));
            assert!(handoff
                .changes_made
                .iter()
                .any(|c| c.summary.starts_with("Assistant proposed:")));
            assert!(handoff
                .relevant_files
                .iter()
                .any(|f| f.path == "src/file_0.rs"));
            assert!(handoff
                .relevant_files
                .iter()
                .any(|f| f.path == "src/file_0.rs" && f.exists_on_disk == Some(true)));
            assert!(handoff
                .stale_warnings
                .iter()
                .any(|w| { w.contains("src/file_0.rs") && w.contains("modified on disk") }));
            assert!(handoff.markdown.contains("## 1. Current Objective"));
            assert!(handoff.markdown.contains("## 10. Suggested Next Action"));
            assert!(!handoff.evidence_refs.is_empty());
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn diagnostics_detects_truncation_coverage_and_setup_failures() {
        let conn = test_db();
        insert_project(&conn, 1, "diag-project", "/tmp/palinex-diag-project");
        insert_session(
            &conn,
            "s1",
            Some(1),
            "claude_code",
            "2026-01-01T10:00:00Z",
            "2026-01-01T10:05:00Z",
            1,
            2,
        );
        insert_session(
            &conn,
            "s2",
            Some(1),
            "claude_code",
            "2026-01-02T10:00:00Z",
            "2026-01-02T10:05:00Z",
            1,
            2,
        );

        conn.execute(
            "INSERT INTO benchmarks (id, name, description, version, origin, language, created_at, updated_at)
             VALUES (1, 'bench', NULL, '1', 'synthetic', 'Rust', '2026-01-01', '2026-01-01')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO benchmark_tasks (
                id, benchmark_id, title, category, difficulty, origin, prompt,
                constraints_json, verification_type, verification_spec_json,
                validation_status, validation_report_json, created_at
             ) VALUES (1, 1, 'task', 'other', 'easy', 'synthetic', 'prompt', '[]',
                       'exact_match', '{}', 'validated', '{}', '2026-01-01')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO arena_runs (
                id, benchmark_id, status, models_json, attempts_per_task, concurrency,
                max_output_tokens, total_requests, completed_requests, estimated_cost_usd, created_at
             ) VALUES (1, 1, 'completed', '[\"m\"]', 1, 1, 512, 4, 4, 0.0, '2026-01-01')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO arena_runs (
                id, benchmark_id, status, models_json, attempts_per_task, concurrency,
                max_output_tokens, total_requests, completed_requests, estimated_cost_usd, created_at
             ) VALUES (2, 1, 'completed', '[\"m\"]', 1, 1, 2048, 4, 4, 0.0, '2026-01-02')",
            [],
        )
        .unwrap();
        for attempt in 1..=4 {
            let (status_512, error_512) = if attempt <= 2 {
                ("passed", None)
            } else {
                (
                    "error",
                    Some("provider response truncated (finish_reason=length)"),
                )
            };
            conn.execute(
                "INSERT INTO arena_results (
                    run_id, task_id, model, attempt, status, response_text,
                    verifier_output_json, input_tokens, output_tokens, latency_ms,
                    cost_usd, error_message, created_at
                 ) VALUES (1, 1, 'm', ?1, ?2, NULL, '{}', 10, 5, 10, 0.0, ?3, '2026-01-01')",
                params![attempt, status_512, error_512],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO arena_results (
                    run_id, task_id, model, attempt, status, response_text,
                    verifier_output_json, input_tokens, output_tokens, latency_ms,
                    cost_usd, error_message, created_at
                 ) VALUES (2, 1, 'm', ?1, 'passed', NULL, '{}', 10, 20, 10, 0.0, NULL, '2026-01-02')",
                params![attempt],
            )
            .unwrap();
        }

        insert_event(
            &conn,
            "s1",
            1,
            "2026-01-01T10:00:00Z",
            "user",
            "message",
            "Set up the project",
            None,
            false,
        );
        insert_event(
            &conn,
            "s1",
            2,
            "2026-01-01T10:00:10Z",
            "tool",
            "tool_result",
            "bash: pytest: command not found",
            Some("Bash"),
            true,
        );
        insert_event(
            &conn,
            "s1",
            3,
            "2026-01-01T10:00:20Z",
            "tool",
            "tool_result",
            "ModuleNotFoundError: No module named 'requests'",
            Some("Bash"),
            true,
        );
        insert_event(
            &conn,
            "s2",
            1,
            "2026-01-02T10:00:00Z",
            "user",
            "message",
            "Run tests",
            None,
            false,
        );
        insert_event(
            &conn,
            "s2",
            2,
            "2026-01-02T10:00:10Z",
            "tool",
            "tool_result",
            "python: No module named 'yaml'",
            Some("Bash"),
            true,
        );

        let report = compute_config_diagnostics(&conn, Some(1)).unwrap();
        let truncation = report
            .diagnostics
            .iter()
            .find(|d| d.category == "output_truncation")
            .expect("output truncation diagnostic");
        assert!(truncation.summary.contains("512"));
        assert!(truncation.summary.contains("2048"));
        assert!(truncation.summary.contains("50.0%"));
        assert!(truncation.summary.contains("100.0%"));
        assert!(truncation
            .recommendation
            .contains("Raise max_output_tokens"));
        assert!(!truncation.evidence_refs.is_empty());

        let setup = report
            .diagnostics
            .iter()
            .find(|d| d.category == "recurring_setup_failures")
            .expect("setup failures diagnostic");
        assert!(setup.summary.contains("command not found"));
        assert!(setup.summary.contains("No module named"));
        assert!(setup.summary.contains("3 time(s)"));
        assert!(setup.evidence_refs.len() >= 2);

        let text = report.format_cli_report();
        assert!(text.contains("output_truncation"));
        assert!(text.contains("recurring_setup_failures"));
    }

    #[test]
    fn diagnostics_detects_repeated_reads_and_verification_friction() {
        let conn = test_db();
        insert_project(
            &conn,
            1,
            "friction-project",
            "/tmp/palinex-friction-project",
        );
        for (idx, sid) in ["s1", "s2", "s3"].iter().enumerate() {
            let day = idx + 1;
            let ts = format!("2026-01-0{day}T10:00:00Z");
            insert_session(&conn, sid, Some(1), "claude_code", &ts, &ts, 1, 2);
            let mut seq = 1i64;
            insert_event(
                &conn,
                sid,
                seq,
                &ts,
                "user",
                "message",
                "Inspect core and run tests",
                None,
                false,
            );
            seq += 1;
            insert_event(
                &conn,
                sid,
                seq,
                &ts,
                "assistant",
                "tool_use",
                r#"{"file_path":"src/core.rs"}"#,
                Some("Read"),
                false,
            );
            seq += 1;
            insert_event(
                &conn,
                sid,
                seq,
                &ts,
                "tool",
                "tool_result",
                "Read file",
                Some("Read"),
                false,
            );
            seq += 1;
            insert_event(
                &conn,
                sid,
                seq,
                &ts,
                "assistant",
                "tool_use",
                r#"{"command":"cargo test"}"#,
                Some("Bash"),
                false,
            );
            seq += 1;
            insert_event(
                &conn,
                sid,
                seq,
                &ts,
                "tool",
                "tool_result",
                "test failed: assertion failed",
                Some("Bash"),
                true,
            );
            seq += 1;
            insert_event(
                &conn,
                sid,
                seq,
                &ts,
                "assistant",
                "tool_use",
                r#"{"file_path":"src/core.rs","old_string":"a","new_string":"b"}"#,
                Some("Edit"),
                false,
            );
            seq += 1;
            insert_event(
                &conn,
                sid,
                seq,
                &ts,
                "tool",
                "tool_result",
                "string-not-found: target snippet not found in src/core.rs",
                Some("Edit"),
                true,
            );
        }

        let report = compute_config_diagnostics(&conn, Some(1)).unwrap();
        let reads = report
            .diagnostics
            .iter()
            .find(|d| d.category == "repeated_context_reads")
            .expect("repeated reads diagnostic");
        assert!(reads.summary.contains("src/core.rs"));
        assert!(reads.recommendation.contains("repo map"));
        assert!(reads.summary.contains("1 file(s)"));

        let friction = report
            .diagnostics
            .iter()
            .find(|d| d.category == "verification_friction")
            .expect("verification friction diagnostic");
        assert!(friction.summary.contains("cargo test"));
        assert!(friction.summary.contains("3 failure(s)"));
        assert!(friction.summary.contains("Edit mismatch"));
        assert!(!friction.evidence_refs.is_empty());
    }

    #[test]
    fn abandoned_work_surfaces_interrupted_trailing_error_and_stalled_sessions() {
        let conn = test_db();
        let tmp = std::env::temp_dir().join(format!(
            "palinex_project_intel_abandoned_{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let root = tmp.to_string_lossy().to_string();
        insert_project(&conn, 1, "abandoned-project", &root);

        insert_session(
            &conn,
            "s_interrupted",
            Some(1),
            "claude_code",
            "2026-12-17T10:00:00Z",
            "2026-12-17T10:05:00Z",
            2,
            1,
        );
        insert_event(
            &conn,
            "s_interrupted",
            1,
            "2026-12-17T10:00:00Z",
            "user",
            "message",
            "Refactor the parser into modules",
            None,
            false,
        );
        insert_event(
            &conn,
            "s_interrupted",
            2,
            "2026-12-17T10:00:10Z",
            "assistant",
            "message",
            "Starting refactor",
            None,
            false,
        );
        insert_event(
            &conn,
            "s_interrupted",
            3,
            "2026-12-17T10:00:20Z",
            "user",
            "message",
            "[Request interrupted by user]",
            None,
            false,
        );

        insert_session(
            &conn,
            "s_trailing_error",
            Some(1),
            "opencode",
            "2026-12-17T11:00:00Z",
            "2026-12-17T11:05:00Z",
            1,
            1,
        );
        insert_event(
            &conn,
            "s_trailing_error",
            1,
            "2026-12-17T11:00:00Z",
            "user",
            "message",
            "Fix the build and run cargo test",
            None,
            false,
        );
        insert_event(
            &conn,
            "s_trailing_error",
            2,
            "2026-12-17T11:00:10Z",
            "assistant",
            "tool_use",
            r#"{"command":"cargo test"}"#,
            Some("Bash"),
            false,
        );
        insert_event(
            &conn,
            "s_trailing_error",
            3,
            "2026-12-17T11:00:11Z",
            "tool",
            "tool_result",
            "error: could not compile parser",
            Some("Bash"),
            true,
        );

        let old_ts = (Utc::now() - chrono::Duration::days(5)).to_rfc3339();
        insert_session(
            &conn,
            "s_stalled",
            Some(1),
            "claude_code",
            &old_ts,
            &old_ts,
            2,
            2,
        );
        insert_event(
            &conn,
            "s_stalled",
            1,
            &old_ts,
            "user",
            "message",
            "Investigate cache invalidation behavior",
            None,
            false,
        );
        insert_event(
            &conn,
            "s_stalled",
            2,
            &old_ts,
            "assistant",
            "message",
            "Still investigating",
            None,
            false,
        );

        let recent_ts = Utc::now().to_rfc3339();
        insert_session(
            &conn,
            "s_recent",
            Some(1),
            "claude_code",
            &recent_ts,
            &recent_ts,
            1,
            1,
        );
        insert_event(
            &conn,
            "s_recent",
            1,
            &recent_ts,
            "user",
            "message",
            "Small question",
            None,
            false,
        );
        insert_event(
            &conn,
            "s_recent",
            2,
            &recent_ts,
            "assistant",
            "message",
            "Answered",
            None,
            false,
        );

        let items = list_abandoned_work(&conn, Some(1)).unwrap();
        let ids: Vec<&str> = items.iter().map(|i| i.session_id.as_str()).collect();
        assert!(ids.contains(&"s_interrupted"));
        assert!(ids.contains(&"s_trailing_error"));
        assert!(ids.contains(&"s_stalled"));
        assert!(!ids.contains(&"s_recent"));

        let interrupted = items
            .iter()
            .find(|i| i.session_id == "s_interrupted")
            .unwrap();
        assert_eq!(interrupted.project_id, 1);
        assert_eq!(interrupted.project_name, "abandoned-project");
        assert!(interrupted.objective.contains("Refactor the parser"));
        assert_eq!(interrupted.repo_exists_on_disk, Some(true));
        assert!(interrupted.suggested_restart_plan.contains("interruption"));
        assert!(!interrupted.evidence_refs.is_empty());

        let trailing = items
            .iter()
            .find(|i| i.session_id == "s_trailing_error")
            .unwrap();
        assert!(trailing.objective.contains("Fix the build"));
        assert!(!trailing.observed_blockers.is_empty());
        assert!(trailing
            .observed_blockers
            .iter()
            .any(|b| b.contains("Compilation failure")));
        assert!(trailing.suggested_restart_plan.contains("blocker"));

        let stalled = items.iter().find(|i| i.session_id == "s_stalled").unwrap();
        assert!(stalled.objective.contains("cache invalidation"));

        let filtered = list_abandoned_work(&conn, Some(999)).unwrap();
        assert!(filtered.is_empty());

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn local_redactor_keeps_repo_paths_readable_and_redacts_secrets() {
        let mut redactor = LocalRedactor::new("C:\\Users\\Alice\\repo");
        let input = "Edited C:\\Users\\Alice\\repo\\src\\lib.rs and C:/Users/Alice/repo/tests/a.rs with key sk-1234567890abcdefghij, contact dev@example.com and token=supersecret123";
        let out = redactor.redact(input);
        assert!(out.contains("src/lib.rs"));
        assert!(out.contains("tests/a.rs"));
        assert!(!out.contains("Users\\Alice"));
        assert!(!out.contains("Users/Alice"));
        assert!(!out.contains("[REDACTED_PATH"));
        assert!(!out.contains("sk-1234567890abcdefghij"));
        assert!(!out.contains("dev@example.com"));
        assert!(!out.contains("supersecret123"));
    }

    #[test]
    fn intelligence_cleans_wrappers_entities_json_errors_and_meta_directives() {
        let conn = test_db();
        insert_project(&conn, 1, "clean-project", "/tmp/palinex-clean-project");
        insert_session(
            &conn,
            "s1",
            Some(1),
            "claude_code",
            "2026-01-01T10:00:00Z",
            "2026-01-01T10:05:00Z",
            2,
            3,
        );
        insert_event(
            &conn,
            "s1",
            1,
            "2026-01-01T10:00:06Z",
            "user",
            "message",
            "<file name=\"src/lib.rs\">Fix &lt;parser&gt; &amp; tests</file><system-reminder>hidden</system-reminder>",
            None,
            false,
        );
        insert_event(
            &conn,
            "s1",
            2,
            "2026-01-01T10:00:01Z",
            "user",
            "message",
            "Reply with exactly OK",
            None,
            false,
        );
        insert_event(
            &conn,
            "s1",
            3,
            "2026-01-01T10:00:02Z",
            "user",
            "message",
            "okay do the checks",
            None,
            false,
        );
        insert_event(
            &conn,
            "s1",
            4,
            "2026-01-01T10:00:03Z",
            "user",
            "message",
            "do not commit",
            None,
            false,
        );
        insert_event(
            &conn,
            "s1",
            5,
            "2026-01-01T10:00:04Z",
            "user",
            "message",
            "just analyze",
            None,
            false,
        );
        insert_event(
            &conn,
            "s1",
            6,
            "2026-01-01T10:00:05Z",
            "user",
            "message",
            "Keep the public API stable and avoid new external dependencies",
            None,
            false,
        );
        for (use_seq, result_seq) in [(7i64, 8i64), (9, 10)] {
            insert_event(
                &conn,
                "s1",
                use_seq,
                "2026-01-01T10:00:10Z",
                "assistant",
                "tool_use",
                r#"{"file_path":"src/lib.rs","old_string":"a","new_string":"b"}"#,
                Some("Edit"),
                false,
            );
            insert_event(
                &conn,
                "s1",
                result_seq,
                "2026-01-01T10:00:11Z",
                "tool",
                "tool_result",
                r#"{"message":"Could not find oldString in src/lib.rs","type":"tool.execution"}"#,
                Some("Edit"),
                true,
            );
        }
        let intel = get_project_intelligence(&conn, 1).unwrap().unwrap();
        assert_eq!(
            intel.last_objective.as_deref(),
            Some("Fix <parser> & tests")
        );
        let handoff = generate_project_handoff(&conn, 1, HandoffBudget::Standard, None).unwrap();
        assert!(!handoff
            .decisions_and_constraints
            .iter()
            .any(|d| d == "do not commit" || d == "just analyze"));
        let blocker = intel
            .known_blockers
            .iter()
            .find(|b| b.signature == "Edit mismatch / string not found")
            .expect("edit mismatch blocker");
        assert!(blocker.sample.contains("Could not find oldString"));
        assert!(!blocker.sample.contains("\"message\""));
        assert!(!blocker.sample.contains("\"type\""));
    }

    #[test]
    fn diagnostics_verification_friction_excludes_file_and_shell_commands() {
        let conn = test_db();
        insert_project(&conn, 1, "friction-clean", "/tmp/palinex-friction-clean");
        for (idx, sid) in ["s1", "s2", "s3"].iter().enumerate() {
            let day = idx + 1;
            let ts = format!("2026-01-0{day}T10:00:00Z");
            insert_session(&conn, sid, Some(1), "claude_code", &ts, &ts, 1, 2);
            let mut seq = 1i64;
            insert_event(
                &conn,
                sid,
                seq,
                &ts,
                "user",
                "message",
                "Run the test suite",
                None,
                false,
            );
            seq += 1;
            for cmd in [
                "cargo test",
                "mkdir -p .pytest_cache",
                "sed -n '1,5p' src/lib.rs",
                "grep -n tsc src/lib.rs",
                "cat tsconfig.json",
                "echo pytest",
                "ls -la",
                "cd /repo && sed -n '1p' src/lib.rs",
                "robocopy a b",
                "taskkill /F /PID 123",
            ] {
                let content = format!(r#"{{"command":"{cmd}"}}"#);
                insert_event(
                    &conn,
                    sid,
                    seq,
                    &ts,
                    "assistant",
                    "tool_use",
                    &content,
                    Some("Bash"),
                    false,
                );
                seq += 1;
                insert_event(
                    &conn,
                    sid,
                    seq,
                    &ts,
                    "tool",
                    "tool_result",
                    "failed",
                    Some("Bash"),
                    true,
                );
                seq += 1;
            }
        }
        let report = compute_config_diagnostics(&conn, Some(1)).unwrap();
        let friction = report
            .diagnostics
            .iter()
            .find(|d| d.category == "verification_friction")
            .expect("verification friction diagnostic");
        assert!(friction.summary.contains("cargo test"));
        for forbidden in [
            "mkdir", "sed ", "grep", "cat ", "echo", "ls ", "robocopy", "taskkill", "tsconfig",
        ] {
            assert!(
                !friction.summary.contains(forbidden),
                "unexpected shell command in friction summary: {forbidden}"
            );
        }
    }

    fn seed_shell_call(
        conn: &Connection,
        session_id: &str,
        command: &str,
        result: Option<(&str, bool)>,
    ) {
        let content = format!(r#"{{"command":"{command}"}}"#);
        insert_event(
            conn,
            session_id,
            2,
            "2026-01-01T10:00:10Z",
            "assistant",
            "tool_use",
            &content,
            Some("Bash"),
            false,
        );
        if let Some((result_content, is_error)) = result {
            insert_event(
                conn,
                session_id,
                3,
                "2026-01-01T10:00:11Z",
                "tool",
                "tool_result",
                result_content,
                Some("Bash"),
                is_error,
            );
        }
    }

    #[test]
    fn shell_call_without_tool_result_is_unconfirmed_not_verified() {
        let conn = test_db();
        insert_project(
            &conn,
            1,
            "unconfirmed-project",
            "/tmp/palinex-unconfirmed-project",
        );
        insert_session(
            &conn,
            "s1",
            Some(1),
            "claude_code",
            "2026-01-01T10:00:00Z",
            "2026-01-01T10:05:00Z",
            1,
            1,
        );
        insert_event(
            &conn,
            "s1",
            1,
            "2026-01-01T10:00:00Z",
            "user",
            "message",
            "Run the linter",
            None,
            false,
        );
        seed_shell_call(&conn, "s1", "cargo clippy", None);

        let intel = get_project_intelligence(&conn, 1).unwrap().unwrap();
        assert!(
            intel
                .verified_commands
                .iter()
                .all(|c| c.command != "cargo clippy"),
            "a shell call without a recorded tool result must not be recommended as verified"
        );
        let handoff = generate_project_handoff(&conn, 1, HandoffBudget::Standard, None).unwrap();
        let attempted = handoff
            .commands_attempted
            .iter()
            .find(|c| c.contains("cargo clippy"))
            .expect("attempted command listed");
        assert!(attempted.contains("unconfirmed (1 run(s))"), "{attempted}");
        assert!(!attempted.contains("pass"), "{attempted}");
        assert!(handoff
            .verification_performed
            .iter()
            .all(|v| !v.contains("cargo clippy")));
    }

    #[test]
    fn shell_call_with_error_tool_result_is_failure_not_verified() {
        let conn = test_db();
        insert_project(&conn, 1, "failed-project", "/tmp/palinex-failed-project");
        insert_session(
            &conn,
            "s1",
            Some(1),
            "claude_code",
            "2026-01-01T10:00:00Z",
            "2026-01-01T10:05:00Z",
            1,
            1,
        );
        insert_event(
            &conn,
            "s1",
            1,
            "2026-01-01T10:00:00Z",
            "user",
            "message",
            "Build the project",
            None,
            false,
        );
        seed_shell_call(
            &conn,
            "s1",
            "cargo build",
            Some(("error: could not compile palinex", true)),
        );

        let intel = get_project_intelligence(&conn, 1).unwrap().unwrap();
        assert!(
            intel
                .verified_commands
                .iter()
                .all(|c| c.command != "cargo build"),
            "a failed shell call must not be recommended as verified"
        );
        let handoff = generate_project_handoff(&conn, 1, HandoffBudget::Standard, None).unwrap();
        let attempted = handoff
            .commands_attempted
            .iter()
            .find(|c| c.contains("cargo build"))
            .expect("attempted command listed");
        assert!(attempted.contains("fail (1 run(s))"), "{attempted}");
        assert!(!attempted.contains("pass"), "{attempted}");
        assert!(handoff
            .known_failures
            .iter()
            .any(|f| f.contains("cargo build")));
    }

    #[test]
    fn shell_call_with_non_error_tool_result_is_confirmed_success() {
        let conn = test_db();
        insert_project(&conn, 1, "passing-project", "/tmp/palinex-passing-project");
        insert_session(
            &conn,
            "s1",
            Some(1),
            "claude_code",
            "2026-01-01T10:00:00Z",
            "2026-01-01T10:05:00Z",
            1,
            1,
        );
        insert_event(
            &conn,
            "s1",
            1,
            "2026-01-01T10:00:00Z",
            "user",
            "message",
            "Run the tests",
            None,
            false,
        );
        seed_shell_call(
            &conn,
            "s1",
            "cargo test",
            Some(("test result: ok. 12 passed", false)),
        );

        let intel = get_project_intelligence(&conn, 1).unwrap().unwrap();
        let cargo = intel
            .verified_commands
            .iter()
            .find(|c| c.command == "cargo test")
            .expect("confirmed success is included in verified commands");
        assert_eq!(cargo.success_count, 1);
        assert_eq!(cargo.failure_count, 0);
        assert_eq!(cargo.unconfirmed_count, 0);
        let handoff = generate_project_handoff(&conn, 1, HandoffBudget::Standard, None).unwrap();
        let attempted = handoff
            .commands_attempted
            .iter()
            .find(|c| c.contains("cargo test"))
            .expect("attempted command listed");
        assert!(attempted.contains("pass (1 run(s))"), "{attempted}");
        assert!(!attempted.contains("unconfirmed"), "{attempted}");
    }

    #[test]
    fn unpaired_truncation_is_not_compared_across_benchmarks() {
        let conn = test_db();
        insert_project(&conn, 1, "unpaired-bench", "/tmp/palinex-unpaired-bench");
        insert_project(&conn, 2, "other-bench", "/tmp/palinex-other-bench");
        conn.execute(
            "INSERT INTO benchmarks (id, name, description, version, origin, language, created_at, updated_at)
             VALUES (1, 'easy-bench', NULL, '1', 'synthetic', 'Rust', '2026-01-01', '2026-01-01'),
                    (2, 'hard-bench', NULL, '1', 'synthetic', 'Rust', '2026-01-01', '2026-01-01')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO benchmark_tasks (
                id, benchmark_id, title, category, difficulty, origin, prompt,
                constraints_json, verification_type, verification_spec_json,
                validation_status, validation_report_json, created_at
             ) VALUES (1, 1, 'task-a', 'other', 'easy', 'synthetic', 'prompt', '[]',
                       'exact_match', '{}', 'validated', '{}', '2026-01-01'),
                      (2, 2, 'task-b', 'other', 'hard', 'synthetic', 'prompt', '[]',
                       'exact_match', '{}', 'validated', '{}', '2026-01-01')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO arena_runs (
                id, benchmark_id, status, models_json, attempts_per_task, concurrency,
                max_output_tokens, total_requests, completed_requests, estimated_cost_usd, created_at
             ) VALUES (1, 1, 'completed', '[\"m\"]', 1, 1, 512, 4, 4, 0.0, '2026-01-01'),
                      (2, 2, 'completed', '[\"m\"]', 1, 1, 2048, 4, 4, 0.0, '2026-01-02')",
            [],
        )
        .unwrap();
        for attempt in 1..=4 {
            let (status_512, error_512) = if attempt <= 2 {
                ("passed", None)
            } else {
                (
                    "error",
                    Some("provider response truncated (finish_reason=length)"),
                )
            };
            conn.execute(
                "INSERT INTO arena_results (
                    run_id, task_id, model, attempt, status, response_text,
                    verifier_output_json, input_tokens, output_tokens, latency_ms,
                    cost_usd, error_message, created_at
                 ) VALUES (1, 1, 'm', ?1, ?2, NULL, '{}', 10, 5, 10, 0.0, ?3, '2026-01-01')",
                params![attempt, status_512, error_512],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO arena_results (
                    run_id, task_id, model, attempt, status, response_text,
                    verifier_output_json, input_tokens, output_tokens, latency_ms,
                    cost_usd, error_message, created_at
                 ) VALUES (2, 2, 'm', ?1, 'passed', NULL, '{}', 10, 20, 10, 0.0, NULL, '2026-01-02')",
                params![attempt],
            )
            .unwrap();
        }

        let report = compute_config_diagnostics(&conn, Some(1)).unwrap();
        let truncation = report
            .diagnostics
            .iter()
            .find(|d| d.category == "output_truncation")
            .expect("unpaired truncation observation");
        assert!(truncation
            .summary
            .contains("Output truncation observed at max_output_tokens=512"));
        assert!(truncation.recommendation.contains("paired replay"));
        assert!(
            !truncation.summary.contains("2048"),
            "unpaired run must not be compared to another benchmark: {}",
            truncation.summary
        );
        assert!(
            !truncation
                .recommendation
                .contains("Raise max_output_tokens from"),
            "unpaired run must not emit a paired budget recommendation"
        );
        assert!(report
            .diagnostics
            .iter()
            .all(|d| !(d.category == "output_truncation"
                && d.recommendation
                    .contains("Raise max_output_tokens from 512 to at least 2048"))));
    }

    #[test]
    fn paired_budget_runs_emit_coverage_delta_recommendation() {
        let conn = test_db();
        insert_project(&conn, 1, "paired-bench", "/tmp/palinex-paired-bench");
        conn.execute(
            "INSERT INTO benchmarks (id, name, description, version, origin, language, created_at, updated_at)
             VALUES (1, 'paired-bench', NULL, '1', 'synthetic', 'Rust', '2026-01-01', '2026-01-01')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO benchmark_tasks (
                id, benchmark_id, title, category, difficulty, origin, prompt,
                constraints_json, verification_type, verification_spec_json,
                validation_status, validation_report_json, created_at
             ) VALUES (1, 1, 'task', 'other', 'easy', 'synthetic', 'prompt', '[]',
                       'exact_match', '{}', 'validated', '{}', '2026-01-01')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO arena_runs (
                id, benchmark_id, status, models_json, attempts_per_task, concurrency,
                max_output_tokens, total_requests, completed_requests, estimated_cost_usd, created_at
             ) VALUES (1, 1, 'completed', '[\"m\"]', 1, 1, 512, 4, 4, 0.0, '2026-01-01'),
                      (2, 1, 'completed', '[\"m\"]', 1, 1, 2048, 4, 4, 0.0, '2026-01-02')",
            [],
        )
        .unwrap();
        for attempt in 1..=4 {
            let (status_512, error_512) = if attempt <= 2 {
                ("passed", None)
            } else {
                (
                    "error",
                    Some("provider response truncated (finish_reason=length)"),
                )
            };
            conn.execute(
                "INSERT INTO arena_results (
                    run_id, task_id, model, attempt, status, response_text,
                    verifier_output_json, input_tokens, output_tokens, latency_ms,
                    cost_usd, error_message, created_at
                 ) VALUES (1, 1, 'm', ?1, ?2, NULL, '{}', 10, 5, 10, 0.0, ?3, '2026-01-01')",
                params![attempt, status_512, error_512],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO arena_results (
                    run_id, task_id, model, attempt, status, response_text,
                    verifier_output_json, input_tokens, output_tokens, latency_ms,
                    cost_usd, error_message, created_at
                 ) VALUES (2, 1, 'm', ?1, 'passed', NULL, '{}', 10, 20, 10, 0.0, NULL, '2026-01-02')",
                params![attempt],
            )
            .unwrap();
        }

        let report = compute_config_diagnostics(&conn, Some(1)).unwrap();
        let truncation = report
            .diagnostics
            .iter()
            .find(|d| d.category == "output_truncation")
            .expect("paired truncation diagnostic");
        assert!(truncation.summary.contains("Paired Arena runs"));
        assert!(truncation.summary.contains("max_output_tokens=512"));
        assert!(truncation.summary.contains("max_output_tokens=2048"));
        assert!(truncation.summary.contains("50.0%"));
        assert!(truncation.summary.contains("100.0%"));
        assert!(truncation
            .recommendation
            .contains("Raise max_output_tokens from 512 to at least 2048"));
        assert!(!truncation.evidence_refs.is_empty());
    }
}
