//! Query types, technical tokenization, project-scoped retrieval, and
//! deterministic candidate construction from local telemetry.
//!
//! Every SQL query here is scoped strictly to the canonical project
//! (including `project_identity` alias rows), so evidence from unrelated
//! projects can never leak into a retrieval result.

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use super::recipe::{
    msvc_setup_recipe, msvc_setup_script, output_reports_failure, output_reports_success,
    verification_recipes,
};
use super::symbols::{defined_symbols, name_stems};
use crate::project_intel::ProjectIntelligence;
use crate::redaction::{RedactionPolicy, Redactor};

const MAX_FTS_TERMS: usize = 12;
const MAX_FTS_ROWS: i64 = 400;
const MAX_PROJECT_EVENTS: usize = 60_000;
const MAX_COMMAND_CHARS: usize = 400;
const MAX_PROSE_CHARS: usize = 320;
const MAX_COMMAND_ITEMS: usize = 24;
// Generous: ranking needs rarely-touched files that match the task.
const MAX_FILE_ITEMS: usize = 600;
/// Most active files whose current definitions are read for each task.
const MAX_SYMBOL_FILES: usize = 250;
/// Sessions in which a command must fail, after its last success, before it
/// stops being offered as a verified command.
const STALE_RECIPE_FAILURE_SESSIONS: usize = 3;
pub(crate) const VERIFIED_BUT_LAST_RUN_FAILED: &str = "Verified earlier; last recorded run failed";
/// Names the errors this setup resolves, so a search for them finds it.
const MSVC_SETUP_TITLE: &str =
    "Windows MSVC build environment (needed when link.exe or cl.exe is not found)";
const MAX_ERROR_ITEMS: usize = 12;
const MAX_MEMORY_ROWS: i64 = 200;
const MAX_TASK_ROWS: i64 = 100;

const STOP_WORDS: &[&str] = &[
    "the",
    "and",
    "for",
    "with",
    "this",
    "that",
    "from",
    "into",
    "have",
    "has",
    "had",
    "need",
    "needs",
    "want",
    "wants",
    "please",
    "make",
    "makes",
    "making",
    "using",
    "use",
    "used",
    "uses",
    "add",
    "adds",
    "fix",
    "fixes",
    "create",
    "creates",
    "update",
    "updates",
    "change",
    "changes",
    "file",
    "files",
    "code",
    "project",
    "repo",
    "repository",
    "session",
    "sessions",
    "task",
    "tasks",
    "run",
    "runs",
    "running",
    "test",
    "tests",
    "should",
    "would",
    "could",
    "must",
    "when",
    "what",
    "where",
    "which",
    "there",
    "their",
    "them",
    "then",
    "than",
    "also",
    "just",
    "like",
    "only",
    "some",
    "more",
    "most",
    "all",
    "any",
    "can",
    "cannot",
    "will",
    "shall",
    "may",
    "might",
    "before",
    "after",
    "while",
    "during",
    "across",
    "between",
    "without",
    "within",
    "over",
    "under",
    "again",
    "once",
    "here",
    "how",
    "why",
    "who",
    "whose",
    "its",
    "our",
    "your",
    "they",
    "she",
    "him",
    "her",
    "was",
    "were",
    "been",
    "being",
    "are",
    "his",
    "hers",
    "did",
    "does",
    "done",
    "get",
    "got",
    "set",
    "put",
    "new",
    "old",
    "other",
    "others",
    "same",
    "such",
    "own",
    "too",
    "very",
    "now",
    "next",
    "first",
    "last",
    "each",
    "every",
    "both",
    "few",
    "many",
    "much",
    "about",
    "against",
    "because",
    "through",
    "above",
    "below",
    "up",
    "down",
    "out",
    "off",
    "onto",
    "via",
    "per",
    "one",
    "two",
    "way",
    "ways",
    "thing",
    "things",
    "stuff",
    "work",
    "works",
    "working",
    "keep",
    "keeps",
    "let",
    "lets",
    "sure",
    "still",
    "already",
    "always",
    "never",
    "ever",
    "yet",
    "another",
    "able",
    "instead",
    "based",
    "is",
    "to",
    "in",
    "on",
    "of",
    "it",
    "as",
    "at",
    "by",
    "or",
    "be",
    "we",
    "if",
    "an",
    "do",
    "no",
    "not",
    "find",
    "investigate",
    "look",
    "understand",
    "explain",
];

/// Build-environment markers that indicate a project-wide environment
/// prerequisite (for example the Windows MSVC `vcvars64.bat` setup).
const ENV_PREREQ_MARKERS: &[&str] = &[
    "vcvars64.bat",
    "vcvars32.bat",
    "vcvarsall.bat",
    "vsdevcmd.bat",
    "x64_native_tools",
    "developer command prompt",
    "msvc",
];

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Token budget for the assembled handoff. `ExplicitTokens(n)` sets an
/// exact target. Estimates are heuristic (rendered characters / 4) and are
/// never presented as provider-exact counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextBudget {
    Compact,
    Standard,
    Detailed,
    ExplicitTokens(usize),
}

impl Default for ContextBudget {
    fn default() -> Self {
        Self::Standard
    }
}

impl ContextBudget {
    /// Parse a budget from free text. Recognizes the named budgets and bare
    /// integers (treated as an explicit token target).
    pub fn from_str_lossy(raw: &str) -> Self {
        let t = raw.trim().to_ascii_lowercase();
        match t.as_str() {
            "compact" => Self::Compact,
            "detailed" => Self::Detailed,
            "standard" => Self::Standard,
            _ => {
                if let Ok(n) = t.parse::<usize>() {
                    if n > 0 {
                        return Self::ExplicitTokens(n);
                    }
                }
                Self::Standard
            }
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Standard => "standard",
            Self::Detailed => "detailed",
            Self::ExplicitTokens(_) => "explicit_tokens",
        }
    }

    /// Heuristic token target for this budget.
    pub fn target_tokens(self) -> usize {
        match self {
            Self::Compact => 450,
            Self::Standard => 1_000,
            Self::Detailed => 2_200,
            Self::ExplicitTokens(n) => n.max(64),
        }
    }
}

/// A retrieval request for an upcoming task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextQuery {
    /// Project to retrieve from. Alias ids are resolved to the canonical
    /// project via `project_identity` when present.
    pub project_id: i64,
    /// The upcoming task, in the user's words. When absent or empty the
    /// retrieval falls back to a conservative project-level handoff.
    #[serde(default)]
    pub task: Option<String>,
    /// Optional session to weight evidence from (boost, never a filter).
    #[serde(default)]
    pub source_session_id: Option<String>,
    /// Paths the task is known to touch. Normalized for Windows and POSIX
    /// separators and used for path-overlap scoring.
    #[serde(default)]
    pub relevant_paths: Vec<String>,
    /// Optional branch name; tokenized into the query terms.
    #[serde(default)]
    pub branch: Option<String>,
    /// Token budget for assembly.
    #[serde(default)]
    pub budget: ContextBudget,
    /// When false (default), file references that no longer exist on disk
    /// are excluded from the handoff (with a stale warning). When true they
    /// are kept and flagged.
    #[serde(default)]
    pub include_stale: bool,
    /// Root used for freshness checks against the resolved project root
    /// (never the process cwd). Defaults to the project's recorded root.
    #[serde(default)]
    pub project_root: Option<std::path::PathBuf>,
}

impl Default for ContextQuery {
    fn default() -> Self {
        Self {
            project_id: 0,
            task: None,
            source_session_id: None,
            relevant_paths: Vec::new(),
            branch: None,
            budget: ContextBudget::Standard,
            include_stale: false,
            project_root: None,
        }
    }
}

/// One piece of ranked project knowledge.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContextItem {
    /// Item category, e.g. `verified_command`, `constraint`,
    /// `environment_prerequisite`, `file_activity`, `recurring_error`,
    /// `error_recovery`, `task_objective`, `event_evidence`,
    /// `instruction_file`, `project_memory`, `observed_command`,
    /// `failed_command`, `unresolved_work`, `recent_change`.
    pub kind: String,
    /// Short human-readable label.
    pub title: String,
    /// Full content. Commands, paths, constraints, and code symbols are
    /// always kept complete; prose may be cut only at whitespace bounds.
    pub content: String,
    /// Weighted ranking score (explicit, explained by `ranking_reasons`).
    pub score: f64,
    /// Human-readable explanations for this item's rank.
    pub ranking_reasons: Vec<String>,
    /// Inspectable evidence references (`event:<id>`, `session:<id>`,
    /// `task:<id>`, `memory:<id>`).
    pub evidence_refs: Vec<String>,
    pub timestamp: Option<String>,
    pub session_id: Option<String>,
    /// Canonical project id this evidence belongs to.
    pub project_id: i64,
    /// Repo-relative paths referenced by this item (normalized separators).
    pub paths: Vec<String>,
    /// Disk availability when checkable against the project root.
    pub available_on_disk: Option<bool>,
    /// True when the reference is missing on disk or changed after the
    /// recorded evidence timestamp.
    pub stale: bool,
    /// Authoritative items (user constraints, independently confirmed
    /// project-wide environment prerequisites) are preserved even when
    /// their lexical similarity to the task is low.
    pub authoritative: bool,
    /// Number of independent sessions this evidence appeared in.
    pub session_count: usize,
    /// How much of the task this file covers by path, defined names and
    /// recorded edits (0 to 1).
    #[serde(default)]
    pub content_match: f64,
    /// Outcome accounting: `confirmed_success`, `confirmed_failure`,
    /// `observed` (outcome unavailable), or `None` for non-command items.
    pub outcome: Option<String>,
}

/// Result of `retrieve_context`: ranked, redacted, project-scoped items.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetrievedContext {
    pub version: String,
    pub project_id: i64,
    pub project_name: String,
    pub task: Option<String>,
    pub query_terms: Vec<String>,
    /// Ranked best-first.
    pub items: Vec<ContextItem>,
    /// How well recorded evidence covers the task: `high`, `medium`, `low`,
    /// or `none` without a task. `low` and `none` use project-level context.
    #[serde(default)]
    pub confidence: String,
    /// True when task-specific evidence was weak or absent and a
    /// conservative project-level fallback was used instead.
    pub fallback_used: bool,
    pub retrieved_at: String,
    /// Number of sessions in scope for the canonical project.
    pub scoped_session_count: i64,
}

// ---------------------------------------------------------------------------
// Tokenization
// ---------------------------------------------------------------------------

fn is_stop_word(term: &str) -> bool {
    STOP_WORDS.contains(&term)
}

fn push_term(terms: &mut Vec<String>, term: &str) {
    let t = term.trim().to_ascii_lowercase();
    let n = t.chars().count();
    if n < 2 || n > 64 || t.chars().all(|c| c.is_ascii_digit()) || is_stop_word(&t) {
        return;
    }
    // Reject punctuation-only tokens (e.g. `&&` from shell commands).
    if !t.chars().any(|c| c.is_ascii_alphanumeric()) {
        return;
    }
    if !terms.contains(&t) {
        terms.push(t);
    }
}

/// Push a whole technical form (filename, snake_case symbol, module path).
/// These bypass stop-word filtering because the separator makes them
/// identifiers, not prose.
fn push_technical(terms: &mut Vec<String>, term: &str) {
    let t = term.trim().to_ascii_lowercase();
    if t.is_empty() || t.len() > 200 {
        return;
    }
    // Reject punctuation-only tokens; a technical identifier always carries
    // at least one alphanumeric character.
    if !t.chars().any(|c| c.is_ascii_alphanumeric()) {
        return;
    }
    if !terms.contains(&t) {
        terms.push(t);
    }
}

fn split_camel(word: &str) -> Vec<String> {
    let chars: Vec<char> = word.chars().collect();
    let mut out = Vec::new();
    let mut start = 0usize;
    for i in 1..chars.len() {
        let prev = chars[i - 1];
        let cur = chars[i];
        let boundary = (prev.is_lowercase() && cur.is_uppercase())
            || (prev.is_ascii_digit() && cur.is_uppercase())
            || (prev.is_uppercase()
                && cur.is_uppercase()
                && i + 1 < chars.len()
                && chars[i + 1].is_lowercase());
        if boundary {
            out.push(chars[start..i].iter().collect());
            start = i;
        }
    }
    out.push(chars[start..].iter().collect());
    out
}

fn has_camel_boundary(word: &str) -> bool {
    let chars: Vec<char> = word.chars().collect();
    if chars.len() < 3 {
        return false;
    }
    chars.windows(2).any(|w| {
        (w[0].is_lowercase() && w[1].is_uppercase())
            || (w[0].is_ascii_digit() && w[1].is_uppercase())
    })
}

fn classify_word(terms: &mut Vec<String>, word: &str) {
    let w = word.trim_matches(|c: char| matches!(c, '.' | '-' | '_' | '/'));
    if w.is_empty() {
        return;
    }
    if w.contains('_') {
        // snake_case / SCREAMING_SNAKE: keep the whole symbol plus parts.
        push_technical(terms, w);
        for part in w.split('_') {
            push_term(terms, part);
        }
        return;
    }
    if has_camel_boundary(w) {
        // camelCase / PascalCase: keep the whole identifier plus parts.
        push_technical(terms, w);
        for part in split_camel(w) {
            push_term(terms, &part);
        }
        return;
    }
    push_term(terms, w);
}

fn classify_piece(terms: &mut Vec<String>, piece: &str) {
    if piece.is_empty() {
        return;
    }
    // Path-like token (src/benchmarks/runner.rs or Windows variant). Must be
    // checked before the filename-with-extension rule so path components are
    // tokenized too (e.g. `schema.rs` inside `src/benchmarks/schema.rs`).
    if piece.contains('/') || piece.contains('\\') {
        let norm = piece.replace('\\', "/");
        push_technical(terms, &norm);
        let trimmed = norm.trim_matches('/');
        for comp in trimmed.split('/') {
            if comp.contains('.') || comp.contains('_') {
                classify_piece(terms, comp);
            } else {
                push_term(terms, comp);
            }
        }
        return;
    }
    // Filename with extension (runner.rs, vcvars64.bat, app.js).
    if let Some((base, ext)) = piece.rsplit_once('.') {
        if !base.is_empty()
            && (1..=8).contains(&ext.chars().count())
            && ext.chars().all(|c| c.is_ascii_alphanumeric())
        {
            push_technical(terms, piece);
            classify_word(terms, base);
            return;
        }
    }
    classify_word(terms, piece);
}

/// Tokenize free text into query/matching terms. Understands snake_case,
/// camelCase, PascalCase, Rust module paths (`benchmarks::leaderboard`),
/// filenames and extensions (`runner.rs`, `vcvars64.bat`), CLI commands
/// (`cargo test --release`), `key=value` pairs (`finish_reason=length`),
/// and error identifiers (`E0425`, `SQLITE_OPEN_READ_ONLY`). Generic stop
/// words are excluded from plain words but never from whole technical
/// identifiers.
pub fn tokenize(text: &str) -> Vec<String> {
    let mut terms: Vec<String> = Vec::new();
    for raw in text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\''
                    | '`'
                    | '<'
                    | '>'
                    | '('
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
                    | ','
                    | ';'
                    | '|'
                    | '!'
                    | '?'
                    | '='
                    | ':'
                    | '@'
            )
    }) {
        if raw.is_empty() {
            continue;
        }
        // A leading '-' marks a CLI flag; drop the dashes but keep the value.
        let piece = raw.trim_matches('-');
        if piece.is_empty() {
            continue;
        }
        classify_piece(&mut terms, piece);
    }
    terms
}

/// Light suffix stripping so word forms meet: redacted, redaction, redact.
/// Identifiers with separators are left alone.
pub(crate) fn stem(term: &str) -> String {
    if term.len() < 5 || !term.chars().all(|c| c.is_ascii_alphabetic()) {
        return term.to_string();
    }
    for suffix in [
        "ations", "ation", "ions", "ings", "ion", "ing", "ers", "ed", "er", "es", "s", "e",
    ] {
        if let Some(root) = term.strip_suffix(suffix) {
            if root.len() >= 4 {
                return root.to_string();
            }
        }
    }
    term.to_string()
}

/// Terms extracted from the query inputs (task, branch, relevant paths).
#[derive(Debug, Clone, Default)]
pub(crate) struct QueryTerms {
    pub terms: Vec<String>,
    pub exact_symbols: HashSet<String>,
    pub path_keys: Vec<String>,
}

pub(crate) fn normalize_path_key(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    for prefix in ["\\\\?\\", "//?/"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest.to_string();
        }
    }
    while s.starts_with("./") {
        s = s[2..].to_string();
    }
    s.trim_end_matches('/').to_ascii_lowercase()
}

pub(crate) fn build_query_terms(
    task: Option<&str>,
    branch: Option<&str>,
    relevant_paths: &[String],
) -> QueryTerms {
    let mut qt = QueryTerms::default();
    let mut all_text = String::new();
    if let Some(t) = task.map(str::trim).filter(|t| !t.is_empty()) {
        all_text.push_str(t);
        all_text.push(' ');
    }
    if let Some(b) = branch.map(str::trim).filter(|b| !b.is_empty()) {
        all_text.push_str(b);
        all_text.push(' ');
    }
    qt.terms = tokenize(&all_text);
    for path in relevant_paths {
        let key = normalize_path_key(path);
        if key.is_empty() || key == "." {
            continue;
        }
        if !qt.path_keys.contains(&key) {
            qt.path_keys.push(key);
        }
        for term in tokenize(path) {
            if !qt.terms.contains(&term) {
                qt.terms.push(term);
            }
        }
    }
    // Exact symbols: any query term that is itself a technical identifier
    // (contains a separator or is an error-code-like identifier).
    for term in &qt.terms {
        if term.contains('_') || term.contains('.') || term.contains('/') || term.contains("::") {
            qt.exact_symbols.insert(term.clone());
        } else if term.chars().any(|c| c.is_ascii_digit())
            && term.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        {
            qt.exact_symbols.insert(term.clone());
        }
    }
    for key in &qt.path_keys {
        qt.exact_symbols.insert(key.clone());
    }
    qt
}

// ---------------------------------------------------------------------------
// Small local helpers (private equivalents of project_intel internals)
// ---------------------------------------------------------------------------

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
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
    let norm = collapse_whitespace(content).to_ascii_lowercase();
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
            | "please continue"
            | "try again"
            | "retry"
    )
}

/// Whether a user message states a standing project rule.
///
/// Chat history is personal. Most messages steer one turn or are simply
/// conversation, and a handoff may be sent to a model provider, so the test
/// is strict: short, impersonal, and phrased as a rule about the project.
/// Missing a rule is cheaper than leaking a private remark.
fn is_standing_rule(text: &str) -> bool {
    let len = text.chars().count();
    if !(12..=280).contains(&len)
        || text.contains(['<', '>', '?', '│'])
        || text.contains("@\"")
        || text.contains("[Usage")
        || text.contains("[Earlier")
        || text.starts_with(['"', '\'', '`', '\\', '[', '/', '(', '#'])
        || text.to_ascii_lowercase().starts_with("error")
        || text.to_ascii_lowercase().starts_with("background job")
    {
        return false;
    }
    let lower = text.to_ascii_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '\''))
        .filter(|w| !w.is_empty())
        .collect();
    // Conversation, and references to something outside the message.
    const CONVERSATIONAL: &[&str] = &[
        "i", "i'm", "im", "am", "me", "my", "mine", "you", "your", "u", "we", "us", "he", "she",
        "ok", "okay", "yes", "yeah", "nah", "ig", "please", "lets", "let's", "now", "this", "that",
        "it", "these", "those", "above", "below", "again", "step", "going", "wait", "just",
        "there", "anything",
    ];
    if words.iter().any(|w| CONVERSATIONAL.contains(w)) {
        return false;
    }
    let has = |w: &str| words.contains(&w);
    let strong = [
        "never", "always", "must", "avoid", "prefer", "don't", "require", "requires",
    ]
    .iter()
    .any(|w| has(w))
        || ["do not", "no external", "no new", "should not"]
            .iter()
            .any(|p| lower.contains(p));
    let names_code = text.split_whitespace().any(|t| {
        t.trim_end_matches(['.', ',', ';'])
            .contains(['.', '_', '/', '`'])
    });
    let weak = ["keep", "only", "preserve", "ensure", "without"]
        .iter()
        .any(|w| has(w));
    strong || (weak && names_code)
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

fn is_read_tool(tool: &str) -> bool {
    let t = tool.to_ascii_lowercase();
    t.contains("read") || t.contains("view_file") || t.contains("open_file") || t == "cat"
}

fn is_edit_tool(tool: &str) -> bool {
    let t = tool.to_ascii_lowercase();
    t.contains("edit")
        || t.contains("write")
        || t.contains("patch")
        || t.contains("replace")
        || t.contains("create_file")
        || t.contains("apply_patch")
}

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

fn json_string_value(content: &str, keys: &[&str]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(content.trim()).ok()?;
    for key in keys {
        if let Some(s) = v.get(*key).and_then(|x| x.as_str()) {
            if !s.trim().is_empty() {
                return Some(s.trim().to_string());
            }
        }
    }
    None
}

fn extract_command(content: &str) -> Option<String> {
    if let Some(cmd) = json_string_value(
        content,
        &["command", "cmd", "script", "command_line", "shell_command"],
    ) {
        return Some(cmd);
    }
    if content.trim_start().starts_with('{') {
        return None;
    }
    let first_line = content.lines().next().unwrap_or("").trim();
    if first_line.is_empty() || first_line.chars().count() > MAX_COMMAND_CHARS {
        return None;
    }
    Some(first_line.to_string())
}

/// One-line form of a command that keeps line breaks as `;` separators, so
/// two commands on two lines are not read as one. Inline scripts keep spaces.
fn flatten_command(cmd: &str) -> String {
    if cmd.contains("<<") || cmd.contains("@'") || cmd.contains("@\"") {
        return collapse_whitespace(cmd);
    }
    cmd.lines()
        .map(collapse_whitespace)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("; ")
}

fn primary_file_path(content: &str) -> Option<String> {
    if let Some(path) = json_string_value(
        content,
        &[
            "file_path",
            "filePath",
            "path",
            "file",
            "filename",
            "target_file",
            "absolute_path",
        ],
    ) {
        return Some(path);
    }
    if content.trim_start().starts_with('{') {
        return None;
    }
    let first_line = content.lines().next().unwrap_or("").trim();
    if first_line.is_empty()
        || first_line.chars().count() > 500
        || first_line.contains(char::is_whitespace)
    {
        return None;
    }
    Some(first_line.to_string())
}

fn to_repo_relative_path(raw: &str, root_path: &str) -> String {
    let mut normalized = crate::wsl::like_root(&raw.trim().replace('\\', "/"), root_path);
    if let Some(rest) = normalized.strip_prefix("//?/") {
        normalized = rest.to_string();
    }
    let root_norm = root_path.trim().replace('\\', "/");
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
        let rel = rel.trim_start_matches("./");
        // A worktree inside the repository is a copy of the same files.
        if let Some(inside) = rel.strip_prefix(".claude/worktrees/") {
            if let Some((_, path)) = inside.split_once('/') {
                return path.to_string();
            }
        }
        return rel.to_string();
    }
    normalized.trim_start_matches("./").to_string()
}

fn truncate_prose(text: &str, max_chars: usize) -> String {
    const ELLIPSIS: &str = "...";
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    if max_chars <= ELLIPSIS.chars().count() {
        return text.chars().take(max_chars).collect();
    }
    let head: String = text
        .chars()
        .take(max_chars - ELLIPSIS.chars().count())
        .collect();
    let head = match head.rfind(char::is_whitespace) {
        Some(idx) => head[..idx].trim_end().to_string(),
        None => head,
    };
    format!("{head}{ELLIPSIS}")
}

// ---------------------------------------------------------------------------
// Local redactor: secrets redacted, repo-relative paths preserved
// ---------------------------------------------------------------------------

fn strip_extended_prefix(p: &str) -> String {
    if let Some(rest) = p.strip_prefix("\\\\?\\") {
        return rest.to_string();
    }
    if let Some(rest) = p.strip_prefix("//?/") {
        return rest.to_string();
    }
    p.to_string()
}

/// Rewrite absolute paths under the project root to repo-relative form so
/// the generic redactor does not mask them. Uses ASCII lowercasing for
/// matching, which preserves byte offsets.
fn rewrite_root_paths(text: &str, root_path: &str) -> String {
    let root = strip_extended_prefix(root_path.trim());
    if root.is_empty() {
        return text.to_string();
    }
    let root_slash = root.replace('\\', "/");
    let mut variants: Vec<String> = vec![root_slash, root];
    variants.dedup();
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < text.len() {
        let prev_ok = i == 0 || {
            let prev = text[..i].chars().next_back().unwrap_or(' ');
            !(prev.is_ascii_alphanumeric() || matches!(prev, '_' | '-' | '.'))
        };
        let mut matched_after: Option<usize> = None;
        if prev_ok {
            for variant in &variants {
                let vb = variant.as_bytes();
                if i + vb.len() <= lower.len() && lower.as_bytes()[i..i + vb.len()] == vb[..] {
                    let after = i + vb.len();
                    let next_ok = after >= text.len() || {
                        let c = text[after..].chars().next().unwrap_or(' ');
                        c == '/' || c == '\\'
                    };
                    if next_ok {
                        matched_after = Some(after);
                        break;
                    }
                }
            }
        }
        if let Some(after) = matched_after {
            let mut cursor = after;
            if cursor < text.len()
                && (text[cursor..].starts_with('/') || text[cursor..].starts_with('\\'))
            {
                cursor += 1;
            }
            let start = cursor;
            while cursor < text.len() {
                let c = text[cursor..].chars().next().unwrap_or(' ');
                if c.is_whitespace()
                    || matches!(
                        c,
                        '"' | '\'' | '`' | '<' | '>' | '|' | ';' | ',' | ')' | ']' | '}' | '('
                    )
                {
                    break;
                }
                cursor += c.len_utf8();
            }
            let rel = &text[start..cursor];
            if rel.is_empty() {
                out.push('.');
            } else {
                out.push_str(&rel.replace('\\', "/"));
            }
            i = cursor;
            continue;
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

/// Local-safe redaction: API keys, tokens, credentials, emails, private
/// keys and URLs are redacted by `crate::redaction::Redactor`; paths under
/// the project root are first rewritten to readable repo-relative form.
pub(crate) struct LocalRedactor {
    inner: Redactor,
    root_path: String,
}

impl LocalRedactor {
    pub(crate) fn new(root_path: &str) -> Self {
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

    pub(crate) fn redact(&mut self, text: &str) -> String {
        let normalized = rewrite_root_paths(text, &self.root_path);
        self.inner.redact(&normalized)
    }
}

// ---------------------------------------------------------------------------
// Project scoping
// ---------------------------------------------------------------------------

pub(crate) fn canonical_project_id(conn: &Connection, project_id: i64) -> Result<i64> {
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
            "({alias}.project_id = ?1 OR {alias}.project_id IN \
             (SELECT project_id FROM project_identity WHERE canonical_project_id = ?1))"
        )
    } else {
        format!("{alias}.project_id = ?1")
    }
}

pub(crate) struct ProjectRowInfo {
    pub id: i64,
    pub name: String,
    pub root_path: String,
    pub has_agents_md: bool,
    pub has_claude_md: bool,
}

fn load_project_row(
    conn: &Connection,
    canonical: i64,
    requested: i64,
) -> Result<Option<ProjectRowInfo>> {
    let load = |pid: i64| -> Result<Option<ProjectRowInfo>> {
        let row = conn
            .query_row(
                "SELECT id, name, root_path, COALESCE(has_agents_md,0), COALESCE(has_claude_md,0)
                 FROM projects WHERE id = ?1",
                params![pid],
                |r| {
                    Ok(ProjectRowInfo {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        root_path: r.get(2)?,
                        has_agents_md: r.get::<_, i64>(3)? != 0,
                        has_claude_md: r.get::<_, i64>(4)? != 0,
                    })
                },
            )
            .optional()?;
        Ok(row)
    };
    if let Some(row) = load(canonical)? {
        return Ok(Some(row));
    }
    if requested != canonical {
        return load(requested);
    }
    Ok(None)
}

// ---------------------------------------------------------------------------
// Event loading and tool-use pairing
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct RawEvent {
    pub id: i64,
    pub session_id: String,
    pub seq: i64,
    pub timestamp: Option<String>,
    pub role: String,
    pub event_type: String,
    pub content: String,
    pub tool_name: Option<String>,
    pub is_error: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct EventMetaInfo {
    pub provenance: String,
    pub is_duplicate: bool,
}

#[derive(Debug, Clone)]
#[allow(dead_code)] // timestamps retained for callers that order sessions
pub(crate) struct SessionInfo {
    pub id: String,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CommandOutcome {
    ConfirmedSuccess,
    ConfirmedFailure,
    OutcomeUnavailable,
}

pub(crate) struct ToolUseInfo {
    pub session_id: String,
    pub event_id: i64,
    pub timestamp: Option<String>,
    pub tool_name: String,
    pub is_shell: bool,
    pub is_read: bool,
    pub is_edit: bool,
    pub is_error: bool,
    pub command: Option<String>,
    pub file_display: Option<String>,
    pub file_key: Option<String>,
    pub result_event_id: Option<i64>,
    pub result_is_error: bool,
    pub result_content: Option<String>,
}

impl ToolUseInfo {
    pub(crate) fn outcome(&self) -> CommandOutcome {
        if self.is_error {
            return CommandOutcome::ConfirmedFailure;
        }
        if self.result_event_id.is_some() {
            if self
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
}

fn load_scoped_sessions(
    conn: &Connection,
    canonical: i64,
    has_identity: bool,
) -> Result<BTreeMap<String, SessionInfo>> {
    let scope = project_scope_clause("s", has_identity);
    let sql = format!(
        "SELECT s.id, s.started_at, s.ended_at FROM sessions s WHERE {scope} \
         ORDER BY s.id ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![canonical], |r| {
        Ok(SessionInfo {
            id: r.get(0)?,
            started_at: r.get(1)?,
            ended_at: r.get(2)?,
        })
    })?;
    let mut map = BTreeMap::new();
    for row in rows {
        let s = row?;
        map.insert(s.id.clone(), s);
    }
    Ok(map)
}

/// Events of the most recent sessions, up to `MAX_PROJECT_EVENTS`. Whole
/// sessions are kept so a tool call never loses its result.
fn load_scoped_events(
    conn: &Connection,
    sessions: &BTreeMap<String, SessionInfo>,
) -> Result<Vec<RawEvent>> {
    let mut recent: Vec<&SessionInfo> = sessions.values().collect();
    recent.sort_by(|a, b| {
        let ts = |s: &SessionInfo| s.ended_at.clone().or_else(|| s.started_at.clone());
        ts(b).cmp(&ts(a)).then_with(|| a.id.cmp(&b.id))
    });
    let mut stmt = conn.prepare(
        "SELECT e.id, e.session_id, e.seq, e.timestamp, e.role, e.event_type, \
                COALESCE(e.content,''), e.tool_name, COALESCE(e.is_error,0)
         FROM events e
         WHERE e.session_id = ?1 AND e.event_type IN ('tool_use','tool_result','message')
         ORDER BY e.seq ASC",
    )?;
    let mut out = Vec::new();
    for session in recent {
        if out.len() >= MAX_PROJECT_EVENTS {
            break;
        }
        let rows = stmt.query_map(params![session.id], |r| {
            Ok(RawEvent {
                id: r.get(0)?,
                session_id: r.get(1)?,
                seq: r.get(2)?,
                timestamp: r.get(3)?,
                role: r.get(4)?,
                event_type: r.get(5)?,
                content: r.get(6)?,
                tool_name: r.get(7)?,
                is_error: r.get::<_, i64>(8)? != 0,
            })
        })?;
        for row in rows {
            out.push(row?);
        }
    }
    out.sort_by(|a, b| a.session_id.cmp(&b.session_id).then(a.seq.cmp(&b.seq)));
    Ok(out)
}

fn load_scoped_event_meta(
    conn: &Connection,
    canonical: i64,
    has_identity: bool,
) -> Result<BTreeMap<i64, EventMetaInfo>> {
    if !crate::adapters::table_exists(conn, "event_metadata")? {
        return Ok(BTreeMap::new());
    }
    let scope = project_scope_clause("s", has_identity);
    let sql = format!(
        "SELECT em.event_id, COALESCE(em.provenance,''), COALESCE(em.is_duplicate,0)
         FROM event_metadata em JOIN sessions s ON s.id = em.session_id
         WHERE {scope}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![canonical], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, i64>(2)?,
        ))
    })?;
    let mut map = BTreeMap::new();
    for row in rows {
        let (id, provenance, dup) = row?;
        map.insert(
            id,
            EventMetaInfo {
                provenance,
                is_duplicate: dup != 0,
            },
        );
    }
    Ok(map)
}

fn build_tool_uses(
    events_by_session: &BTreeMap<String, Vec<usize>>,
    events: &[RawEvent],
    project_root: &str,
) -> Vec<ToolUseInfo> {
    let mut out: Vec<ToolUseInfo> = Vec::new();
    for (session_id, indices) in events_by_session {
        let mut pending: Vec<usize> = Vec::new();
        for &idx in indices {
            let ev = &events[idx];
            if ev.event_type == "tool_use" {
                let tool_name = ev.tool_name.clone().unwrap_or_default();
                let (file_display, file_key) = match primary_file_path(&ev.content)
                    .map(|p| to_repo_relative_path(&p, project_root))
                {
                    Some(d) if !d.is_empty() && d != "." => {
                        (Some(d.clone()), Some(d.to_ascii_lowercase()))
                    }
                    _ => (None, None),
                };
                let command = extract_command(&ev.content).map(|c| flatten_command(&c));
                out.push(ToolUseInfo {
                    session_id: session_id.clone(),
                    event_id: ev.id,
                    timestamp: ev.timestamp.clone(),
                    tool_name: tool_name.clone(),
                    is_shell: is_shell_tool(&tool_name),
                    is_read: is_read_tool(&tool_name),
                    is_edit: is_edit_tool(&tool_name),
                    is_error: ev.is_error,
                    command,
                    file_display,
                    file_key,
                    result_event_id: None,
                    result_is_error: false,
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
                        .position(|&i| out[i].tool_name.eq_ignore_ascii_case(tn))
                        .unwrap_or(0)
                } else {
                    0
                };
                let i = pending.remove(pos);
                out[i].result_event_id = Some(ev.id);
                out[i].result_is_error = ev.is_error;
                out[i].result_content = Some(ev.content.clone());
                if ev.is_error {
                    out[i].is_error = true;
                }
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Candidate builders
// ---------------------------------------------------------------------------

pub(crate) fn base_item(kind: &str, project_id: i64) -> ContextItem {
    ContextItem {
        kind: kind.to_string(),
        title: String::new(),
        content: String::new(),
        score: 0.0,
        ranking_reasons: Vec::new(),
        evidence_refs: Vec::new(),
        timestamp: None,
        session_id: None,
        project_id,
        paths: Vec::new(),
        available_on_disk: None,
        stale: false,
        authoritative: false,
        session_count: 1,
        content_match: 0.0,
        outcome: None,
    }
}

fn build_refs(event_ids: &[i64], sessions: &BTreeSet<String>, limit: usize) -> Vec<String> {
    let mut refs = Vec::new();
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

/// Paths that are still absolute after being made relative to the root.
fn is_outside_project(path: &str) -> bool {
    path.contains("[REDACTED_")
        || path.contains(':')
        || path.starts_with(['/', '~'])
        || path.starts_with("../")
}

/// Mistakes of the agent's own tools, not failures of the project.
fn is_agent_tool_slip(content: &str) -> bool {
    let lower = content.to_ascii_lowercase();
    crate::project_intel::is_edit_mismatch_content(content)
        || lower.contains("oldstring")
        || lower.contains("cannot read binary file")
        || lower.contains("<tool_use_error>")
        || lower.contains("hook error")
        || lower.contains("has not been read yet")
        || lower.contains("file not found")
        || lower.contains("[no output; output file")
        || lower.contains("file \"<stdin>\"")
}

/// Orchestration prompts written for sub-agents, not the user's own goals.
fn is_agent_brief(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("<file name=")
        || lower.contains("<agent-message")
        || lower.contains("<task-notification>")
        || lower.contains("coordinator sent a message")
        || lower.contains("you are a subagent")
        || lower.contains("runtime-context")
        || lower.contains("<background-result")
        || lower.contains("base directory for this skill")
        || lower.contains("attached prompt")
        || lower.contains("# role:")
        || lower.contains("read-only task")
}

fn mentions_env_prereq(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    ENV_PREREQ_MARKERS.iter().any(|m| lower.contains(m))
}

/// Windows MSVC environment setup scripts that are project-wide build
/// prerequisites even when observed in only one confirmed session.
fn is_windows_msvc_bat(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "vcvars64.bat",
        "vcvars32.bat",
        "vcvarsall.bat",
        "vsdevcmd.bat",
    ]
    .iter()
    .any(|m| lower.contains(m))
}

/// Eviction priority for aggregated command items when the candidate list
/// exceeds `MAX_COMMAND_ITEMS`: environment prerequisites and verified
/// commands must never be evicted by alphabetical observed shell noise.
fn command_priority(kind: &str) -> u8 {
    match kind {
        "environment_prerequisite" => 0,
        "verified_command" => 1,
        "error_recovery" => 2,
        "failed_command" => 3,
        "observed_command" => 4,
        _ => 5,
    }
}

struct Builders<'a> {
    conn: &'a Connection,
    project: &'a ProjectRowInfo,
    canonical: i64,
    redactor: LocalRedactor,
    events: &'a [RawEvent],
    events_by_session: BTreeMap<String, Vec<usize>>,
    meta: &'a BTreeMap<i64, EventMetaInfo>,
    tool_uses: Vec<ToolUseInfo>,
}

impl<'a> Builders<'a> {
    /// Command knowledge reduced to what a new agent can use: the setup a
    /// build needs, the verification commands that passed, and the ones that
    /// currently fail. Only an observed passing result counts as confirmed.
    fn command_items(&mut self) -> Vec<ContextItem> {
        #[derive(Default)]
        struct Agg {
            success: BTreeSet<String>,
            failure: BTreeSet<String>,
            unconfirmed: BTreeSet<String>,
            success_events: Vec<i64>,
            failure_events: Vec<i64>,
            other_events: Vec<i64>,
            last_success: Option<String>,
            failure_times: Vec<(String, String)>,
            last_failure: Option<String>,
            last_seen: Option<String>,
        }
        fn newest(slot: &mut Option<String>, ts: Option<&str>) {
            if let Some(t) = ts {
                if slot.as_deref().map(|c| t > c).unwrap_or(true) {
                    *slot = Some(t.to_string());
                }
            }
        }
        let mut recipes: BTreeMap<String, Agg> = BTreeMap::new();
        let mut setups: BTreeMap<String, Agg> = BTreeMap::new();
        for tu in &self.tool_uses {
            if !tu.is_shell {
                continue;
            }
            let Some(cmd) = tu.command.as_deref().filter(|c| !c.is_empty()) else {
                continue;
            };
            let mut outcome = tu.outcome();
            let found = verification_recipes(cmd);
            // The tool's own summary is better evidence than the exit code of
            // whatever filter the agent piped it through.
            if let Some(output) = tu.result_content.as_deref() {
                if output_reports_failure(output) {
                    outcome = CommandOutcome::ConfirmedFailure;
                } else if output_reports_success(output) {
                    outcome = CommandOutcome::ConfirmedSuccess;
                }
            }
            let compound = found.len() > 1;
            let setup = msvc_setup_script(cmd).map(|p| (true, msvc_setup_recipe(&p)));
            let targets = found.into_iter().map(|r| (false, r)).chain(setup);
            for (is_setup, text) in targets {
                let map = if is_setup { &mut setups } else { &mut recipes };
                let agg = map.entry(text).or_default();
                newest(&mut agg.last_seen, tu.timestamp.as_deref());
                let (sessions, events) = match outcome {
                    CommandOutcome::ConfirmedSuccess => {
                        newest(&mut agg.last_success, tu.timestamp.as_deref());
                        (&mut agg.success, &mut agg.success_events)
                    }
                    // A failure of `a && b` cannot be attributed to either.
                    CommandOutcome::ConfirmedFailure if !compound => {
                        newest(&mut agg.last_failure, tu.timestamp.as_deref());
                        if let Some(t) = tu.timestamp.as_deref() {
                            agg.failure_times
                                .push((tu.session_id.clone(), t.to_string()));
                        }
                        (&mut agg.failure, &mut agg.failure_events)
                    }
                    _ => (&mut agg.unconfirmed, &mut agg.other_events),
                };
                sessions.insert(tu.session_id.clone());
                if events.len() < 8 {
                    events.push(tu.event_id);
                }
            }
        }

        let mut items = Vec::new();
        // The setup that worked in the most sessions, never several variants.
        if let Some((text, agg)) = setups
            .iter()
            .filter(|(_, a)| !a.success.is_empty())
            .max_by_key(|(_, a)| a.success.len())
        {
            let mut item = base_item("environment_prerequisite", self.canonical);
            item.title = MSVC_SETUP_TITLE.to_string();
            item.content = text.clone();
            item.authoritative = true;
            item.session_count = agg.success.len();
            item.outcome = Some("confirmed_success".to_string());
            item.timestamp = agg.last_success.clone();
            item.evidence_refs = build_refs(&agg.success_events, &agg.success, 8);
            items.push(item);
        }
        for (text, agg) in &recipes {
            let content = self.redactor.redact(text);
            // Later failures contradict an old success. One failing run is
            // normal development; several sessions mean the recipe is stale.
            let failed_since: BTreeSet<&str> = agg
                .failure_times
                .iter()
                .filter(|(_, t)| agg.last_success.as_deref().is_none_or(|s| t.as_str() > s))
                .map(|(sid, _)| sid.as_str())
                .collect();
            let contradicted = failed_since.len() >= STALE_RECIPE_FAILURE_SESSIONS;
            let (kind, title, outcome, sessions, events, ts) =
                if !agg.success.is_empty() && !contradicted {
                    (
                        "verified_command",
                        if failed_since.is_empty() {
                            "Verified verification command"
                        } else {
                            VERIFIED_BUT_LAST_RUN_FAILED
                        },
                        "confirmed_success",
                        &agg.success,
                        &agg.success_events,
                        &agg.last_success,
                    )
                } else if !agg.failure.is_empty() {
                    (
                        "failed_command",
                        "Command whose last recorded run failed",
                        "confirmed_failure",
                        &agg.failure,
                        &agg.failure_events,
                        &agg.last_failure,
                    )
                } else {
                    (
                        "observed_command",
                        "Observed command (outcome unconfirmed)",
                        "observed",
                        &agg.unconfirmed,
                        &agg.other_events,
                        &agg.last_seen,
                    )
                };
            let mut item = base_item(kind, self.canonical);
            item.title = title.to_string();
            item.content = content;
            item.session_count = sessions.len();
            item.outcome = Some(outcome.to_string());
            item.timestamp = ts.clone();
            item.evidence_refs = build_refs(events, sessions, 8);
            items.push(item);
        }
        items.sort_by(|a, b| {
            command_priority(&a.kind)
                .cmp(&command_priority(&b.kind))
                .then_with(|| b.session_count.cmp(&a.session_count))
                .then_with(|| a.content.cmp(&b.content))
        });
        items.truncate(MAX_COMMAND_ITEMS);
        items
    }

    /// File activity hotspots (normalized Windows & POSIX relative paths).
    fn file_items(&mut self) -> Vec<ContextItem> {
        struct FAgg {
            display: String,
            key: String,
            reads: i64,
            edits: i64,
            sessions: BTreeSet<String>,
            event_ids: Vec<i64>,
            last_ts: Option<String>,
        }
        let mut aggs: BTreeMap<String, FAgg> = BTreeMap::new();
        for tu in &self.tool_uses {
            let (Some(display), Some(key)) = (tu.file_display.as_deref(), tu.file_key.as_deref())
            else {
                continue;
            };
            let counts = tu.is_read || (tu.is_edit && !tu.is_error);
            if !counts {
                continue;
            }
            let entry = aggs.entry(key.to_string()).or_insert_with(|| FAgg {
                display: display.to_string(),
                key: key.to_string(),
                reads: 0,
                edits: 0,
                sessions: BTreeSet::new(),
                event_ids: Vec::new(),
                last_ts: None,
            });
            if tu.is_read {
                entry.reads += 1;
            }
            if tu.is_edit && !tu.is_error {
                entry.edits += 1;
            }
            entry.sessions.insert(tu.session_id.clone());
            if entry.event_ids.len() < 12 {
                entry.event_ids.push(tu.event_id);
            }
            if let Some(t) = tu.timestamp.as_deref() {
                if entry.last_ts.as_deref().map(|c| t > c).unwrap_or(true) {
                    entry.last_ts = Some(t.to_string());
                }
            }
        }
        let mut list: Vec<FAgg> = aggs.into_values().collect();
        list.sort_by(|a, b| {
            (b.reads + b.edits)
                .cmp(&(a.reads + a.edits))
                .then_with(|| a.key.cmp(&b.key))
        });
        list.truncate(MAX_FILE_ITEMS);
        let mut items = Vec::new();
        for agg in list {
            let mut item = base_item("file_activity", self.canonical);
            item.title = "File activity".to_string();
            item.content = self.redactor.redact(&agg.display);
            if is_outside_project(&item.content) {
                continue; // Outside the project: scratch files, agent memory.
            }
            item.paths.push(item.content.clone());
            item.session_count = agg.sessions.len();
            item.timestamp = agg.last_ts;
            item.evidence_refs = build_refs(&agg.event_ids, &agg.sessions, 8);
            items.push(item);
        }
        items
    }

    /// Authoritative user constraints from human-authored messages.
    /// Continuation summaries, system-injected text, control messages and
    /// duplicates are excluded.
    fn constraint_items(&mut self) -> Vec<ContextItem> {
        struct CAgg {
            display: String,
            sessions: BTreeSet<String>,
            event_ids: Vec<i64>,
            last_ts: Option<String>,
        }
        let mut aggs: BTreeMap<String, CAgg> = BTreeMap::new();
        for (session_id, indices) in &self.events_by_session {
            for &idx in indices {
                let ev = &self.events[idx];
                if ev.role != "user" || ev.event_type != "message" {
                    continue;
                }
                let cleaned = collapse_whitespace(&ev.content);
                if cleaned.is_empty() || is_control_text(&cleaned) || is_non_human_message(&cleaned)
                {
                    continue;
                }
                if let Some(meta) = self.meta.get(&ev.id) {
                    if meta.is_duplicate || meta.provenance == "control_message" {
                        continue;
                    }
                    if !meta.provenance.is_empty()
                        && meta.provenance != "human"
                        && meta.provenance != "unknown"
                    {
                        continue;
                    }
                }
                if !is_standing_rule(&cleaned) {
                    continue;
                }
                let lower = cleaned.to_ascii_lowercase();
                let entry = aggs.entry(lower).or_insert_with(|| CAgg {
                    display: cleaned.clone(),
                    sessions: BTreeSet::new(),
                    event_ids: Vec::new(),
                    last_ts: None,
                });
                entry.sessions.insert(session_id.clone());
                if entry.event_ids.len() < 8 {
                    entry.event_ids.push(ev.id);
                }
                if let Some(t) = ev.timestamp.as_deref() {
                    if entry.last_ts.as_deref().map(|c| t > c).unwrap_or(true) {
                        entry.last_ts = Some(t.to_string());
                    }
                }
            }
        }
        let mut items = Vec::new();
        for agg in aggs.values() {
            let mut item = base_item("constraint", self.canonical);
            item.title = "User constraint".to_string();
            item.content = self.redactor.redact(&agg.display);
            item.authoritative = true;
            item.session_count = agg.sessions.len();
            item.timestamp = agg.last_ts.clone();
            item.evidence_refs = build_refs(&agg.event_ids, &agg.sessions, 8);
            if let Some(sid) = agg.sessions.iter().next() {
                item.session_id = Some(sid.clone());
            }
            items.push(item);
        }
        items
    }

    /// Historical task objectives from the `tasks` table.
    fn task_objective_items(&mut self) -> Vec<ContextItem> {
        let mut items = Vec::new();
        let conn = self.conn;
        let task_cols = crate::adapters::table_columns(conn, "tasks").unwrap_or_default();
        if task_cols.is_empty() {
            return items;
        }
        let has = |name: &str| task_cols.iter().any(|c| c == name);
        let req_sel = if has("requirements_json") {
            "COALESCE(t.requirements_json,'[]')"
        } else {
            "'[]'"
        };
        let session_sel = if has("session_id") {
            "t.session_id"
        } else {
            "NULL"
        };
        let outcome_sel = if has("outcome_classification") {
            "COALESCE(t.outcome_classification,'')"
        } else {
            "''"
        };
        let has_identity = crate::adapters::table_exists(conn, "project_identity").unwrap_or(false);
        let scope = project_scope_clause("t", has_identity);
        let sql = format!(
            "SELECT t.id, t.title, COALESCE(t.objective,''), COALESCE(t.status,''), \
                    {outcome_sel}, {req_sel}, {session_sel}, COALESCE(t.updated_at, t.created_at, '')
             FROM tasks t WHERE {scope}
             ORDER BY COALESCE(t.updated_at, t.created_at, '') DESC
             LIMIT {MAX_TASK_ROWS}"
        );
        let rows: Vec<(
            i64,
            String,
            String,
            String,
            String,
            String,
            Option<String>,
            String,
        )> = {
            let Ok(mut stmt) = conn.prepare(&sql) else {
                return items;
            };
            let Ok(mapped) = stmt.query_map(params![self.canonical], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            }) else {
                return items;
            };
            let mut out = Vec::new();
            for row in mapped {
                if let Ok(v) = row {
                    out.push(v);
                }
            }
            out
        };
        for (id, title, objective, status, outcome, req_json, session_id, updated_at) in rows {
            let text = if objective.trim().is_empty() {
                title.trim()
            } else {
                objective.trim()
            };
            if text.is_empty() {
                continue;
            }
            let redacted = self.redactor.redact(&truncate_prose(text, MAX_PROSE_CHARS));
            let cleaned = collapse_whitespace(&redacted);
            if is_agent_brief(&cleaned) {
                continue;
            }
            let status_label = if status.trim().is_empty() {
                outcome
            } else {
                status
            };
            let mut item = base_item("task_objective", self.canonical);
            item.title = "Historical task objective".to_string();
            item.content = format!("Task {status_label}: {cleaned}");
            item.session_id = session_id;
            item.timestamp = if updated_at.trim().is_empty() {
                None
            } else {
                Some(updated_at)
            };
            item.evidence_refs = vec![format!("task:{id}")];
            let item_timestamp = item.timestamp.clone();
            items.push(item);
            // Task requirements are authoritative user constraints.
            if let Ok(serde_json::Value::Array(arr)) =
                serde_json::from_str::<serde_json::Value>(&req_json)
            {
                for req in arr.iter().filter_map(|x| x.as_str()) {
                    let req_text = collapse_whitespace(&self.redactor.redact(req));
                    if !is_standing_rule(&req_text) {
                        continue;
                    }
                    let mut ritem = base_item("constraint", self.canonical);
                    ritem.title = "Task requirement (user-specified)".to_string();
                    ritem.content = req_text;
                    ritem.authoritative = true;
                    ritem.timestamp = item_timestamp.clone();
                    ritem.evidence_refs = vec![format!("task:{id}")];
                    items.push(ritem);
                }
            }
        }
        items
    }

    /// Related historical errors, aggregated by deterministic signature.
    fn error_items(&mut self) -> Vec<ContextItem> {
        struct EAgg {
            signature: String,
            sample: String,
            occurrences: i64,
            sessions: BTreeSet<String>,
            event_ids: Vec<i64>,
            last_seen: Option<String>,
        }
        let mut aggs: BTreeMap<String, EAgg> = BTreeMap::new();
        let mut matched_results: BTreeSet<i64> = BTreeSet::new();
        for tu in &self.tool_uses {
            if let Some(rid) = tu.result_event_id {
                matched_results.insert(rid);
            }
        }
        for ev in self.events {
            let is_error_result =
                ev.event_type == "tool_result" && ev.is_error && !matched_results.contains(&ev.id);
            let is_error_use = ev.event_type == "tool_use" && ev.is_error;
            if !is_error_result && !is_error_use {
                continue;
            }
            let signature =
                crate::tasks::classify_error_content(ev.tool_name.as_deref(), &ev.content)
                    .to_string();
            if is_agent_tool_slip(&ev.content) {
                continue;
            }
            let sample = self
                .redactor
                .redact(&truncate_prose(&collapse_whitespace(&ev.content), 200));
            let entry = aggs.entry(signature.clone()).or_insert_with(|| EAgg {
                signature,
                sample: String::new(),
                occurrences: 0,
                sessions: BTreeSet::new(),
                event_ids: Vec::new(),
                last_seen: None,
            });
            if entry.sample.is_empty() {
                entry.sample = sample;
            }
            entry.occurrences += 1;
            entry.sessions.insert(ev.session_id.clone());
            if entry.event_ids.len() < 12 {
                entry.event_ids.push(ev.id);
            }
            if let Some(t) = ev.timestamp.as_deref() {
                if entry.last_seen.as_deref().map(|c| t > c).unwrap_or(true) {
                    entry.last_seen = Some(t.to_string());
                }
            }
        }
        // Paired tool errors (a tool_use whose tool_result failed) carry the
        // error text on the result; collect them from the paired tool uses.
        for tu in &self.tool_uses {
            if !tu.is_error {
                continue;
            }
            let raw = tu
                .result_content
                .as_deref()
                .filter(|c| !c.trim().is_empty())
                .unwrap_or("");
            if raw.is_empty() || is_agent_tool_slip(raw) {
                continue;
            }
            let signature =
                crate::tasks::classify_error_content(Some(&tu.tool_name), raw).to_string();
            let sample = self
                .redactor
                .redact(&truncate_prose(&collapse_whitespace(raw), 200));
            let entry = aggs.entry(signature.clone()).or_insert_with(|| EAgg {
                signature,
                sample: String::new(),
                occurrences: 0,
                sessions: BTreeSet::new(),
                event_ids: Vec::new(),
                last_seen: None,
            });
            if entry.sample.is_empty() {
                entry.sample = sample;
            }
            entry.occurrences += 1;
            entry.sessions.insert(tu.session_id.clone());
            if entry.event_ids.len() < 12 && !entry.event_ids.contains(&tu.event_id) {
                entry.event_ids.push(tu.event_id);
            }
            if let Some(t) = tu.timestamp.as_deref() {
                if entry.last_seen.as_deref().map(|c| t > c).unwrap_or(true) {
                    entry.last_seen = Some(t.to_string());
                }
            }
        }
        let mut list: Vec<EAgg> = aggs.into_values().collect();
        list.sort_by(|a, b| {
            b.occurrences
                .cmp(&a.occurrences)
                .then_with(|| a.signature.cmp(&b.signature))
        });
        list.truncate(MAX_ERROR_ITEMS);
        let mut items = Vec::new();
        for agg in list {
            let mut item = base_item("recurring_error", self.canonical);
            item.title = format!("Historical error: {}", agg.signature);
            item.content = agg.sample;
            item.session_count = agg.sessions.len();
            item.timestamp = agg.last_seen;
            item.evidence_refs = build_refs(&agg.event_ids, &agg.sessions, 8);
            items.push(item);
        }
        items
    }

    /// Instruction files already indexed on the project row.
    fn instruction_file_items(&mut self) -> Vec<ContextItem> {
        let mut names: Vec<&str> = Vec::new();
        if self.project.has_agents_md {
            names.push("AGENTS.md");
        }
        if self.project.has_claude_md {
            names.push("CLAUDE.md");
        }
        let mut items = Vec::new();
        for name in names {
            let mut item = base_item("instruction_file", self.canonical);
            item.title = "Indexed project instruction file".to_string();
            item.content = name.to_string();
            item.paths.push(name.to_string());
            items.push(item);
        }
        items
    }

    /// Optional `project_memory` rows, read defensively so the module works
    /// both before and after the migration that creates the table. Supports
    /// the full migration-012 shape (`canonical_project_id`,
    /// `display_content`/`normalized_content`, `kind`, `freshness_state`,
    /// `superseded_by`, `relevant_paths_json`, `distinct_session_count`) as
    /// well as simpler `project_id`/`content` shapes.
    fn project_memory_items(&mut self) -> Vec<ContextItem> {
        let mut items = Vec::new();
        let conn = self.conn;
        let Ok(true) = crate::adapters::table_exists(conn, "project_memory") else {
            return items;
        };
        let Ok(cols) = crate::adapters::table_columns(conn, "project_memory") else {
            return items;
        };
        if cols.is_empty() {
            return items;
        }
        let has = |name: &str| cols.iter().any(|c| c == name);
        let pid_col = if has("canonical_project_id") {
            "canonical_project_id"
        } else if has("project_id") {
            "project_id"
        } else {
            return items;
        };
        let text_col = [
            "display_content",
            "normalized_content",
            "content",
            "summary",
            "text",
            "note",
            "value",
            "body",
        ]
        .iter()
        .find(|c| has(c))
        .copied();
        let Some(text_col) = text_col else {
            return items;
        };
        let kind_col = ["kind", "category", "type", "topic"]
            .iter()
            .find(|c| has(c))
            .copied();
        let ts_col = ["updated_at", "created_at", "last_confirmed_at", "timestamp"]
            .iter()
            .find(|c| has(c))
            .copied();
        let id_sel = if has("id") { "m.id" } else { "NULL" };
        let kind_sel = kind_col
            .map(|c| format!("COALESCE(m.{c},'')"))
            .unwrap_or_else(|| "''".to_string());
        let ts_sel = ts_col
            .map(|c| format!("m.{c}"))
            .unwrap_or_else(|| "NULL".to_string());
        let session_sel = if has("session_id") {
            "m.session_id".to_string()
        } else {
            "NULL".to_string()
        };
        let freshness_sel = if has("freshness_state") {
            "COALESCE(m.freshness_state,'')".to_string()
        } else {
            "''".to_string()
        };
        let paths_sel = if has("relevant_paths_json") {
            "COALESCE(m.relevant_paths_json,'[]')".to_string()
        } else {
            "'[]'".to_string()
        };
        let sessions_sel = if has("distinct_session_count") {
            "COALESCE(m.distinct_session_count,1)".to_string()
        } else {
            "1".to_string()
        };
        let superseded_sel = if has("superseded_by") {
            "COALESCE(m.superseded_by,'')".to_string()
        } else {
            "''".to_string()
        };
        // Scope strictly to the canonical project.
        let filter = format!(
            "m.{pid_col} = ?1 AND {}",
            crate::sources::visible_memory_condition(conn, "m")
        );
        let sql = format!(
            "SELECT {id_sel}, m.{text_col}, {kind_sel}, {ts_sel}, {session_sel}, \
                    {freshness_sel}, {paths_sel}, {sessions_sel}, {superseded_sel}
             FROM project_memory m WHERE {filter}
             ORDER BY {ts_sel} DESC LIMIT {MAX_MEMORY_ROWS}"
        );
        let rows: Vec<(
            Option<i64>,
            String,
            String,
            Option<String>,
            Option<String>,
            String,
            String,
            i64,
            String,
        )> = {
            let Ok(mut stmt) = conn.prepare(&sql) else {
                return items;
            };
            let Ok(mapped) = stmt.query_map(params![self.canonical], |r| {
                Ok((
                    r.get::<_, Option<i64>>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, String>(8)?,
                ))
            }) else {
                return items;
            };
            let mut out = Vec::new();
            for row in mapped {
                if let Ok(v) = row {
                    out.push(v);
                }
            }
            out
        };
        for (id, text, kind, ts, session, freshness, paths_json, sessions, superseded) in rows {
            // Superseded memories are historical, not current guidance.
            let freshness_lower = freshness.trim().to_ascii_lowercase();
            if !superseded.trim().is_empty() || freshness_lower == "superseded" {
                continue;
            }
            let redacted = self
                .redactor
                .redact(&truncate_prose(&text, MAX_PROSE_CHARS));
            let cleaned = collapse_whitespace(&redacted);
            if cleaned.is_empty() {
                continue;
            }
            let kind_lower = kind.trim().to_ascii_lowercase();
            // Confirmed durable environment recipes stored as project
            // memory surface as authoritative environment prerequisites
            // instead of generic memory notes.
            let env_recipe_kind = matches!(
                kind_lower.as_str(),
                "setup_prerequisite" | "environment_requirement" | "build_command" | "test_command"
            );
            let env_confirmed = freshness_lower == "confirmed"
                || sessions >= 2
                || (is_windows_msvc_bat(&cleaned) && freshness_lower != "stale");
            if env_recipe_kind && mentions_env_prereq(&cleaned) && env_confirmed {
                let mut item = base_item("environment_prerequisite", self.canonical);
                item.title = MSVC_SETUP_TITLE.to_string();
                item.content = cleaned;
                item.authoritative = true;
                item.outcome = Some("confirmed_success".to_string());
                item.timestamp = ts;
                item.session_id = session;
                item.session_count = sessions.max(1) as usize;
                if let Some(mid) = id {
                    item.evidence_refs.push(format!("memory:{mid}"));
                }
                items.push(item);
                continue;
            }
            // Commands already appear as recipes. Entries that embed raw tool
            // output JSON or whole shell scripts are evidence, not guidance.
            if kind_lower.ends_with("_command")
                || matches!(
                    kind_lower.as_str(),
                    "verification_recipe" | "setup_prerequisite" | "environment_requirement"
                )
                // "B ran after error A" is searchable through recall. It is
                // too weak to volunteer.
                || kind_lower == "troubleshooting_resolution"
                || kind_lower == "component_entrypoint"
                || freshness_lower == "stale"
                || (matches!(
                    kind_lower.as_str(),
                    "architectural_constraint" | "user_preference"
                ) && !is_standing_rule(&cleaned))
            {
                continue;
            }
            let mut item = base_item("project_memory", self.canonical);
            item.title = if kind.trim().is_empty() {
                "Project memory".to_string()
            } else {
                format!("Project memory: {}", kind.trim())
            };
            if !freshness.trim().is_empty() && freshness_lower != "observed" {
                item.title.push_str(&format!(" [{}]", freshness.trim()));
            }
            item.content = cleaned;
            item.timestamp = ts;
            item.session_id = session;
            item.session_count = sessions.max(1) as usize;
            if let Ok(serde_json::Value::Array(arr)) =
                serde_json::from_str::<serde_json::Value>(&paths_json)
            {
                for p in arr.iter().filter_map(|x| x.as_str()) {
                    let p = p.trim();
                    if !p.is_empty() && item.paths.len() < 8 {
                        item.paths.push(self.redactor.redact(p));
                    }
                }
            }
            if let Some(mid) = id {
                item.evidence_refs.push(format!("memory:{mid}"));
            }
            items.push(item);
        }
        items
    }
}

// ---------------------------------------------------------------------------
// FTS-backed event evidence
// ---------------------------------------------------------------------------

struct FtsEvent {
    id: i64,
    session_id: String,
    timestamp: Option<String>,
    role: String,
    event_type: String,
    content: String,
}

/// Indexed full-text matches for the task, best first.
fn fts_matched_events(
    conn: &Connection,
    canonical: i64,
    has_identity: bool,
    match_expr: &str,
) -> Result<Vec<FtsEvent>> {
    let scope = project_scope_clause("s", has_identity);
    let sql = format!(
        "SELECT e.id, e.session_id, e.timestamp, e.role, e.event_type, COALESCE(e.content,'')
         FROM events_fts
         JOIN events e ON e.id = events_fts.rowid
         JOIN sessions s ON s.id = e.session_id
         WHERE events_fts MATCH ?2 AND {scope}
           AND e.event_type IN ('tool_use','message')
         ORDER BY events_fts.rank
         LIMIT {MAX_FTS_ROWS}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![canonical, match_expr], |r| {
        Ok(FtsEvent {
            id: r.get(0)?,
            session_id: r.get(1)?,
            timestamp: r.get(2)?,
            role: r.get(3)?,
            event_type: r.get(4)?,
            content: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Where the task's terms occur for one file.
#[derive(Default)]
struct FileTerms {
    /// In the path or in a name defined in the current file.
    named: HashSet<String>,
    /// Only in the text of recorded edits.
    edited: HashSet<String>,
}

/// How much of the task each file covers, from 0 to 1. Terms are weighted by
/// rarity across files: a word that appears in most files says little, and a
/// word that appears in none counts against every file. Names count in full,
/// edit text counts half.
fn file_coverage(
    task_stems: &BTreeSet<String>,
    files: &BTreeMap<String, FileTerms>,
) -> BTreeMap<String, f64> {
    let total = files.len() as f64;
    let weights: Vec<(&String, f64)> = task_stems
        .iter()
        .map(|t| {
            let with_term = files
                .values()
                .filter(|f| f.named.contains(t) || f.edited.contains(t))
                .count() as f64;
            (t, ((total + 1.0) / (with_term + 0.5)).ln().max(0.05))
        })
        .collect();
    let all: f64 = weights.iter().map(|(_, w)| w).sum();
    files
        .iter()
        .map(|(file, terms)| {
            let hit: f64 = weights
                .iter()
                .map(|(t, w)| {
                    if terms.named.contains(*t) {
                        *w
                    } else if terms.edited.contains(*t) {
                        w * 0.5
                    } else {
                        0.0
                    }
                })
                .sum();
            (file.clone(), if all > 0.0 { hit / all } else { 0.0 })
        })
        .collect()
}

fn build_fts_match_expr(terms: &[String]) -> Option<String> {
    let mut quoted: Vec<String> = Vec::new();
    for t in terms {
        if t.is_empty() || t.chars().all(|c| c == '"') {
            continue;
        }
        // Never send punctuation-only or non-token phrases to FTS5.
        if !t.chars().any(|c| c.is_ascii_alphanumeric()) {
            continue;
        }
        // Prefix match on the stem, so "redacted" also finds "redaction".
        let root = stem(t);
        let piece = format!("\"{}\"*", root.replace('"', "\"\""));
        if !quoted.contains(&piece) {
            quoted.push(piece);
        }
        if quoted.len() >= MAX_FTS_TERMS {
            break;
        }
    }
    if quoted.is_empty() {
        None
    } else {
        Some(quoted.join(" OR "))
    }
}

// ---------------------------------------------------------------------------
// Public retrieval entry point
// ---------------------------------------------------------------------------

/// Retrieve ranked, redacted, project-scoped context items for an upcoming
/// task. Deterministic: the same database state and query produce the same
/// result. Never includes evidence from other projects, never fabricates
/// relevance, and never promotes unconfirmed commands to verified.
pub fn retrieve_context(conn: &Connection, query: &ContextQuery) -> Result<RetrievedContext> {
    let canonical = canonical_project_id(conn, query.project_id)?;
    let Some(project) = load_project_row(conn, canonical, query.project_id)? else {
        return Err(anyhow!("project {} not found", query.project_id));
    };
    let has_identity = crate::adapters::table_exists(conn, "project_identity")?;
    let effective_root: PathBuf = query
        .project_root
        .clone()
        .unwrap_or_else(|| PathBuf::from(&project.root_path));

    let task_text = query
        .task
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_string);
    let qt = build_query_terms(
        task_text.as_deref(),
        query.branch.as_deref(),
        &query.relevant_paths,
    );

    // Task-independent candidates are derived once per scan, then reused.
    let fingerprint = format!(
        "{}|{}|{}|{}",
        crate::context_retrieval::CONTEXT_RETRIEVAL_VERSION,
        crate::prepared::evidence_fingerprint(
            conn,
            canonical,
            &project_scope_clause("s", has_identity)
        )?,
        memory_fingerprint(conn),
        project.root_path
    );
    let candidates: CandidateSet = crate::prepared::get_or_build(
        conn,
        &format!("context_candidates:{canonical}"),
        &fingerprint,
        || build_candidates(conn, &project, canonical, has_identity),
    )?;
    let now_ts = Utc::now().timestamp();
    let scoped_session_count = candidates.session_count;
    let mut items = candidates.items;

    // Full-text evidence: which files were edited with the task's terms in
    // them, and which user messages or notes discuss them.
    let mut fts_terms: Vec<String> = qt.terms.clone();
    for key in &qt.path_keys {
        if !fts_terms.contains(key) {
            fts_terms.push(key.clone());
        }
    }
    if let Some(match_expr) = build_fts_match_expr(&fts_terms) {
        let task_stems: BTreeSet<String> = qt.terms.iter().map(|t| stem(t)).collect();
        let task_stem_set: HashSet<String> = task_stems.iter().cloned().collect();
        let mut files: BTreeMap<String, FileTerms> = BTreeMap::new();
        for item in items
            .iter()
            .filter(|i| i.kind == "file_activity")
            .take(MAX_SYMBOL_FILES)
        {
            let mut named = name_stems(&item.content);
            for (name, _) in defined_symbols(&effective_root.join(&item.content)) {
                named.extend(name_stems(&name));
            }
            named.retain(|t| task_stems.contains(t));
            let key = item.content.replace('\\', "/").to_ascii_lowercase();
            files.entry(key).or_default().named = named;
        }
        let mut redactor = LocalRedactor::new(&project.root_path);
        for ev in fts_matched_events(conn, canonical, has_identity, &match_expr)? {
            if ev.event_type == "tool_use" {
                if let Some(path) = primary_file_path(&ev.content) {
                    let key = to_repo_relative_path(&path, &project.root_path).to_ascii_lowercase();
                    let stems = tokenize(&ev.content)
                        .iter()
                        .map(|t| stem(t))
                        .filter(|t| task_stems.contains(t))
                        .collect::<HashSet<_>>();
                    files.entry(key).or_default().edited.extend(stems);
                }
                continue;
            }
            if ev.role == "system" {
                continue;
            }
            let cleaned = collapse_whitespace(&ev.content);
            if cleaned.is_empty() || is_non_human_message(&cleaned) || is_control_text(&cleaned) {
                continue;
            }
            let duplicate: bool = conn
                .query_row(
                    "SELECT COALESCE(is_duplicate,0) FROM event_metadata WHERE event_id = ?1",
                    params![ev.id],
                    |r| r.get::<_, i64>(0),
                )
                .is_ok_and(|d| d != 0);
            if duplicate {
                continue;
            }
            let content = redactor.redact(&truncate_prose(&cleaned, MAX_PROSE_CHARS));
            if content.is_empty() || is_agent_brief(&content) {
                continue;
            }
            // Quote a past message only when it is clearly about the task.
            let overlap = name_stems(&content).intersection(&task_stem_set).count();
            if ev.role != "assistant" && overlap * 2 < task_stem_set.len() {
                continue;
            }
            let (kind, title) = if ev.role == "assistant" {
                ("assistant_note", "Assistant note (unverified)")
            } else {
                ("event_evidence", "User message evidence")
            };
            let mut item = base_item(kind, canonical);
            item.title = title.to_string();
            item.content = content;
            item.timestamp = ev.timestamp.clone();
            item.session_id = Some(ev.session_id.clone());
            item.evidence_refs = vec![format!("event:{}", ev.id)];
            items.push(item);
        }
        let file_matches = file_coverage(&task_stems, &files);
        for item in items.iter_mut().filter(|i| i.kind == "file_activity") {
            let key = item.content.replace('\\', "/").to_ascii_lowercase();
            item.content_match = file_matches.get(&key).copied().unwrap_or(0.0);
        }
    }

    // Disk availability against the resolved project root (never cwd).
    apply_disk_availability(&mut items, &effective_root);

    // Ranking with explicit reasons.
    let source_session = query
        .source_session_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    crate::context_retrieval::ranker::rank_items(&mut items, &qt, source_session, now_ts);

    // Abstain when the evidence does not really cover the task: one stray
    // keyword match must not displace useful project-level context.
    let has_task = task_text.is_some();
    let confidence = if has_task {
        retrieval_confidence(&items, &qt)
    } else {
        "none"
    };
    let fallback_used = matches!(confidence, "none" | "low");

    // Merge confirmed project-intelligence verified commands in BOTH modes,
    // not only in fallback: task-aware runs must keep project-wide
    // environment prerequisites and verified commands. Deduplicated by
    // lowercase normalized command against items already aggregated from
    // events so nothing is promoted that was not already confirmed.
    let mut intel_added = false;
    if let Some(intel) = candidates.intel {
        let mut seen_commands: HashSet<String> = items
            .iter()
            .filter(|it| {
                matches!(
                    it.kind.as_str(),
                    "verified_command"
                        | "environment_prerequisite"
                        | "error_recovery"
                        | "failed_command"
                        | "observed_command"
                )
            })
            .map(|it| collapse_whitespace(&it.content).to_ascii_lowercase())
            .collect();
        let has_setup = items.iter().any(|i| i.kind == "environment_prerequisite");
        for cmd in &intel.verified_commands {
            let session_count = cmd
                .evidence_refs
                .iter()
                .filter(|r| r.starts_with("session:"))
                .count()
                .max(1);
            let setup = msvc_setup_script(&cmd.command)
                .filter(|_| !has_setup)
                .map(|p| ("environment_prerequisite", msvc_setup_recipe(&p)));
            let recipes = verification_recipes(&cmd.command)
                .into_iter()
                .map(|r| ("verified_command", r));
            for (kind, content) in setup.into_iter().chain(recipes) {
                if !seen_commands.insert(content.to_ascii_lowercase()) {
                    continue;
                }
                let mut item = base_item(kind, canonical);
                item.title = if kind == "verified_command" {
                    "Verified verification command".to_string()
                } else {
                    MSVC_SETUP_TITLE.to_string()
                };
                item.authoritative = kind == "environment_prerequisite";
                item.content = content;
                item.session_count = session_count;
                item.outcome = Some("confirmed_success".to_string());
                item.evidence_refs = cmd.evidence_refs.clone();
                items.push(item);
                intel_added = true;
            }
        }
        // Central files join in every mode so partial matches can be blended
        // with them; the assembler decides how many to show.
        let known: HashSet<String> = items
            .iter()
            .filter(|i| i.kind == "file_activity")
            .map(|i| i.content.to_ascii_lowercase())
            .collect();
        for file in &intel.central_files {
            if known.contains(&file.path.to_ascii_lowercase()) || is_outside_project(&file.path) {
                continue;
            }
            let mut item = base_item("file_activity", canonical);
            item.title = "Central file".to_string();
            item.content = file.path.clone();
            item.paths.push(file.path.to_ascii_lowercase());
            item.session_count = file.session_count.max(1) as usize;
            item.evidence_refs = file.evidence_refs.clone();
            items.push(item);
            intel_added = true;
        }
        if fallback_used {
            // Conservative project-level handoff: keep project-wide evidence
            // (central files, blockers, outstanding work) and enrich with
            // the existing project-intelligence summary.
            for blocker in intel
                .known_blockers
                .iter()
                .filter(|b| !is_agent_tool_slip(&b.sample))
            {
                let mut item = base_item("recurring_error", canonical);
                item.title = format!("Known blocker: {}", blocker.signature);
                item.content = blocker.sample.clone();
                item.session_count = blocker.session_count.max(1) as usize;
                item.timestamp = blocker.last_seen.clone();
                item.evidence_refs = blocker.evidence_refs.clone();
                items.push(item);
            }
            for work in &intel.unresolved_work {
                let mut item = base_item("unresolved_work", canonical);
                item.title = "Unresolved work".to_string();
                item.content = work.clone();
                items.push(item);
            }
            if let Some(objective) = &intel.last_objective {
                let mut item = base_item("task_objective", canonical);
                item.title = "Last recorded objective".to_string();
                item.content = objective.clone();
                item.session_id = intel.last_session_id.clone();
                items.push(item);
            }
            intel_added = true;
        }
    }
    if intel_added {
        // Re-rank the merged set (both task-aware and fallback modes).
        crate::context_retrieval::ranker::rank_items(&mut items, &qt, source_session, now_ts);
    }

    Ok(RetrievedContext {
        version: crate::context_retrieval::CONTEXT_RETRIEVAL_VERSION.to_string(),
        project_id: canonical,
        project_name: project.name,
        task: task_text,
        query_terms: qt.terms.clone(),
        items,
        confidence: confidence.to_string(),
        fallback_used,
        retrieved_at: Utc::now().to_rfc3339(),
        scoped_session_count,
    })
}

/// Task-independent retrieval input for one project.
#[derive(Serialize, Deserialize)]
struct CandidateSet {
    items: Vec<ContextItem>,
    intel: Option<ProjectIntelligence>,
    session_count: i64,
}

fn memory_fingerprint(conn: &Connection) -> String {
    let stat = |sql: &str| -> String {
        conn.query_row(sql, [], |r| {
            Ok(format!(
                "{}:{}",
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?
            ))
        })
        .unwrap_or_default()
    };
    format!(
        "{}|{}",
        stat("SELECT COUNT(*), COALESCE(MAX(updated_at),'') FROM project_memory"),
        stat("SELECT COUNT(*), COALESCE(MAX(updated_at),'') FROM tasks"),
    )
}

fn build_candidates(
    conn: &Connection,
    project: &ProjectRowInfo,
    canonical: i64,
    has_identity: bool,
) -> Result<CandidateSet> {
    let sessions = load_scoped_sessions(conn, canonical, has_identity)?;
    let events = load_scoped_events(conn, &sessions)?;
    let meta = load_scoped_event_meta(conn, canonical, has_identity)?;
    let mut events_by_session: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (idx, ev) in events.iter().enumerate() {
        events_by_session
            .entry(ev.session_id.clone())
            .or_default()
            .push(idx);
    }
    let tool_uses = build_tool_uses(&events_by_session, &events, &project.root_path);
    let mut builders = Builders {
        conn,
        project,
        canonical,
        redactor: LocalRedactor::new(&project.root_path),
        events: &events,
        events_by_session,
        meta: &meta,
        tool_uses,
    };
    let mut items = builders.command_items();
    items.extend(builders.file_items());
    items.extend(builders.constraint_items());
    items.extend(builders.task_objective_items());
    items.extend(builders.error_items());
    items.extend(builders.instruction_file_items());
    items.extend(builders.project_memory_items());
    Ok(CandidateSet {
        items,
        intel: crate::project_intel::get_project_intelligence(conn, canonical).unwrap_or(None),
        session_count: sessions.len() as i64,
    })
}

/// How well the ranked file and knowledge evidence covers the task.
///
/// * `high`: the task names a known path or symbol, or one file matches by
///   name and its recorded edits cover most of the task.
/// * `medium`: a file matches by name or by edits, with partial coverage.
/// * `low`: at most a stray keyword match.
fn retrieval_confidence(items: &[ContextItem], qt: &QueryTerms) -> &'static str {
    let task_stems: BTreeSet<String> = qt.terms.iter().map(|t| stem(t)).collect();
    if task_stems.is_empty() {
        return if qt.path_keys.is_empty() {
            "low"
        } else {
            "high"
        };
    }
    let mut best: f64 = 0.0;
    let mut best_named: f64 = 0.0;
    for item in items.iter().filter(|i| {
        matches!(
            i.kind.as_str(),
            "file_activity"
                | "recurring_error"
                | "project_memory"
                | "environment_prerequisite"
                | "verified_command"
        ) && is_task_related(i)
    }) {
        if item
            .ranking_reasons
            .iter()
            .any(|r| r.starts_with("exact symbol") || r.starts_with("path overlap"))
        {
            return "high";
        }
        let stems: HashSet<String> = tokenize(&format!("{} {}", item.title, item.content))
            .iter()
            .map(|t| stem(t))
            .collect();
        let named = task_stems.iter().filter(|t| stems.contains(*t)).count() as f64
            / task_stems.len() as f64;
        let coverage = named.max(item.content_match);
        best = best.max(coverage);
        if named > 0.0 {
            best_named = best_named.max(coverage);
        }
    }
    if best_named >= 0.5 {
        "high"
    } else if best_named >= 0.3 || best >= 0.6 {
        "medium"
    } else {
        "low"
    }
}

/// Whether ranking found a concrete link between an item and the task.
pub(crate) fn is_task_related(item: &ContextItem) -> bool {
    item.ranking_reasons.iter().any(|r| {
        r.starts_with("task term overlap")
            || r.starts_with("exact symbol")
            || r.starts_with("path overlap")
            || r.starts_with("file covers")
    })
}

fn apply_disk_availability(items: &mut [ContextItem], root: &Path) {
    if !crate::wsl::is_dir(root) {
        return;
    }
    for item in items.iter_mut() {
        if item.paths.is_empty() || item.kind == "environment_prerequisite" {
            continue;
        }
        let Some(path_text) = item.paths.first() else {
            continue;
        };
        if path_text.contains("[REDACTED_") || path_text.is_empty() {
            continue;
        }
        let candidate = if Path::new(path_text).is_absolute() {
            PathBuf::from(path_text)
        } else {
            root.join(path_text)
        };
        match std::fs::metadata(&candidate) {
            Ok(meta) => {
                item.available_on_disk = Some(true);
                // Flag files modified after the recorded evidence timestamp.
                if let (Some(recorded), Ok(modified)) = (
                    item.timestamp.as_deref().and_then(parse_ts),
                    meta.modified(),
                ) {
                    if let Ok(mod_ts) = modified.duration_since(std::time::UNIX_EPOCH) {
                        if (mod_ts.as_secs() as i64) > recorded.timestamp() {
                            item.stale = true;
                        }
                    }
                }
            }
            Err(_) => {
                item.available_on_disk = Some(false);
                item.stale = true;
            }
        }
    }
}

#[cfg(test)]
mod standing_rule_tests {
    use super::is_standing_rule;

    #[test]
    fn keeps_project_rules_and_drops_conversation() {
        for rule in [
            "Never change the leaderboard JSON schema without updating the version constant.",
            "SQLite only; no external databases.",
            "Keep ui/index.html free of inline scripts; all logic stays in ui/app.js.",
            "Do not introduce a vector database",
        ] {
            assert!(is_standing_rule(rule), "lost rule: {rule}");
        }
        for chat in [
            "i wonder if i am doing this only to avoid applying anywhere",
            "keep going",
            "nah keep it",
            "okay do the checks. step4. do not commit.",
            "Keep this length",
            "its only me.",
            "Leave name only",
            "are there any bugs? do not commit anything",
            "<task-notification> never mind",
        ] {
            assert!(!is_standing_rule(chat), "kept conversation: {chat}");
        }
    }
}
