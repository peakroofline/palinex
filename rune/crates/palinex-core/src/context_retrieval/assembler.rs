//! Budget-aware assembly of a task handoff from retrieved context items.
//!
//! Each section gets a share of the token budget, so no single kind of
//! evidence can crowd out the rest. Unused share flows to the sections that
//! still have useful entries, and the rendered result is trimmed until it
//! fits the budget. Commands, paths and constraints are included complete or
//! skipped. Near-identical statements are dropped, and entries without a
//! link to the task are left out of task-aware handoffs.

use anyhow::Result;
use chrono::Utc;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::query::{
    is_task_related, stem, tokenize, ContextItem, ContextQuery, RetrievedContext,
    VERIFIED_BUT_LAST_RUN_FAILED,
};
use super::recipe::recipe_family;
use super::symbols::{defined_symbols, name_stems};
use super::CONTEXT_RETRIEVAL_VERSION;

/// Heuristic token estimate note. Estimates are rendered-character counts
/// divided by 4; they are not provider-exact.
pub const TOKEN_ESTIMATE_NOTE: &str =
    "Heuristic estimate (rendered characters / 4); not provider-exact.";

const HEADER_RESERVE_TOKENS: usize = 70;
const MAX_STALE_WARNINGS: usize = 3;
const MAX_EVIDENCE_REFS: usize = 24;
const DEDUP_JACCARD_THRESHOLD: f64 = 0.75;
const MIN_PROSE_TOKENS_TO_TRUNCATE: usize = 16;
const MAX_VERIFICATION_COMMANDS: usize = 4;
/// Central files kept next to strong task matches, as orientation.
const ORIENTATION_FILES: usize = 2;
const MAX_SYMBOLS_PER_FILE: usize = 3;

/// One rendered line in a handoff section.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffEntry {
    /// The item kind this entry was rendered from (`objective` for the
    /// objective line).
    pub item_kind: String,
    /// Fully rendered entry text (complete command/path/constraint when the
    /// entry carries one).
    pub text: String,
    pub evidence_refs: Vec<String>,
    pub score: f64,
}

/// A titled group of entries in the handoff.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffSection {
    pub kind: String,
    pub title: String,
    pub entries: Vec<HandoffEntry>,
}

/// Assembly accounting. `estimated_tokens` is explicitly a heuristic
/// estimate, not a provider-exact token count.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssemblyStats {
    pub candidate_count: usize,
    pub selected_count: usize,
    pub omitted_count: usize,
    pub estimated_tokens: usize,
    pub token_estimate_note: String,
    pub evidence_refs: Vec<String>,
    pub stale_warning_count: usize,
    pub fallback_used: bool,
}

/// A complete, budgeted handoff for an upcoming task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssembledHandoff {
    pub version: String,
    pub project_id: i64,
    pub project_name: String,
    pub task: Option<String>,
    pub generated_at: String,
    pub budget: String,
    pub budget_target_tokens: usize,
    /// Retrieval confidence: `high`, `medium`, `low`, or `none`.
    #[serde(default)]
    pub confidence: String,
    pub fallback_used: bool,
    pub sections: Vec<HandoffSection>,
    pub stale_warnings: Vec<String>,
    pub stats: AssemblyStats,
    pub markdown: String,
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn token_set(text: &str) -> HashSet<String> {
    tokenize(&collapse_whitespace(text).to_ascii_lowercase())
        .into_iter()
        .collect()
}

fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() && b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    if union == 0.0 {
        0.0
    } else {
        inter / union
    }
}

fn entry_cost(text: &str) -> usize {
    text.chars().count().div_ceil(4) + 2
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

struct SectionSpec {
    kind: &'static str,
    title: &'static str,
    item_kinds: &'static [&'static str],
    /// Percent of the budget reserved for this section.
    share: usize,
}

const fn spec(
    kind: &'static str,
    title: &'static str,
    item_kinds: &'static [&'static str],
    share: usize,
) -> SectionSpec {
    SectionSpec {
        kind,
        title,
        item_kinds,
        share,
    }
}

/// Sections in display order.
const SECTION_SPECS: &[SectionSpec] = &[
    spec(
        "constraints",
        "Constraints & environment prerequisites",
        &["environment_prerequisite", "constraint"],
        22,
    ),
    spec(
        "commands",
        "Verification commands",
        &["verified_command"],
        14,
    ),
    spec("files", "Relevant files", &["file_activity"], 32),
    spec(
        "failures",
        "Known failures & recoveries",
        &["error_recovery", "recurring_error", "failed_command"],
        12,
    ),
    spec("memory", "Project memory", &["project_memory"], 10),
    spec(
        "history",
        "Related history",
        &["task_objective", "event_evidence"],
        8,
    ),
    spec(
        "instructions",
        "Project instructions",
        &["instruction_file"],
        2,
    ),
    spec("outstanding", "Outstanding work", &["unresolved_work"], 0),
];

/// Who receives unused budget first, and (reversed) who is trimmed first.
const SECTION_PRIORITY: &[&str] = &[
    "constraints",
    "commands",
    "files",
    "failures",
    "memory",
    "instructions",
    "history",
    "outstanding",
];

fn section_cap(kind: &str, target: usize) -> usize {
    let (compact, standard, detailed) = match kind {
        "constraints" => (4, 12, 16),
        "commands" => (2, MAX_VERIFICATION_COMMANDS, 6),
        "files" => (6, 10, 16),
        "failures" => (2, 4, 8),
        "memory" => (2, 4, 8),
        "history" => (1, 2, 5),
        "instructions" => (2, 2, 2),
        _ => (0, 2, 4),
    };
    if target < 800 {
        compact
    } else if target < 1_800 {
        standard
    } else {
        detailed
    }
}

/// Kinds whose content must never be truncated mid-string: commands, paths,
/// constraints and code symbols.
const PROTECTED_KINDS: &[&str] = &[
    "constraint",
    "environment_prerequisite",
    "verified_command",
    "observed_command",
    "failed_command",
    "error_recovery",
    "file_activity",
    "instruction_file",
];

fn is_protected(kind: &str) -> bool {
    PROTECTED_KINDS.contains(&kind)
}

fn render_entry_text(item: &ContextItem, symbols: &[String]) -> String {
    let content = &item.content;
    let sessions = match item.session_count {
        0 | 1 => "1 session".to_string(),
        n => format!("{n} sessions"),
    };
    match item.kind.as_str() {
        "environment_prerequisite" => {
            format!("Builds need this setup (worked in {sessions}): `{content}`")
        }
        "verified_command" if item.title == VERIFIED_BUT_LAST_RUN_FAILED => {
            format!("`{content}` — passed in {sessions}, but the last recorded run failed")
        }
        "verified_command" => format!("`{content}` — passed in {sessions}"),
        "failed_command" => format!("`{content}` — last recorded runs failed ({sessions})"),
        "error_recovery" | "recurring_error" => format!("{content} ({sessions})"),
        "file_activity" if !symbols.is_empty() => {
            format!("`{content}` — {} ({sessions})", symbols.join(", "))
        }
        "file_activity" => format!("`{content}` ({sessions})"),
        "instruction_file" => format!("Read `{content}`"),
        _ => content.to_string(),
    }
}

/// Definitions in the current file whose names match the task, as
/// `name:line`. Read from disk, so line numbers are current.
fn matching_symbols(path: &Path, task_stems: &HashSet<String>) -> Vec<String> {
    let mut found: Vec<(usize, usize, String)> = Vec::new();
    for (name, line) in defined_symbols(path) {
        let hits = name_stems(&name).intersection(task_stems).count();
        if hits > 0 && !found.iter().any(|(_, _, n)| *n == name) {
            found.push((hits, line, name));
        }
    }
    found.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    found
        .into_iter()
        .take(MAX_SYMBOLS_PER_FILE)
        .map(|(_, line, name)| format!("{name}:{line}"))
        .collect()
}

/// Assemble a budgeted task handoff for the given query. Retrieves context
/// internally; the result never contains evidence from other projects and
/// never truncates commands mid-string.
pub fn assemble_task_handoff(conn: &Connection, query: &ContextQuery) -> Result<AssembledHandoff> {
    let mut query = query.clone();
    if query.project_root.is_none() {
        query.project_root = crate::project_intel::project_root_path(conn, query.project_id)?;
    }
    let ctx = super::query::retrieve_context(conn, &query)?;
    Ok(assemble_from_context(ctx, &query))
}

/// Candidates for one section, best first, with entries that would only add
/// noise at this confidence level removed.
fn section_candidates<'a>(
    spec: &SectionSpec,
    ctx: &'a RetrievedContext,
    cap: usize,
) -> Vec<&'a ContextItem> {
    let mut list: Vec<&ContextItem> = ctx
        .items
        .iter()
        .filter(|it| spec.item_kinds.contains(&it.kind.as_str()))
        .collect();
    match spec.kind {
        // Setup first, then standing rules.
        "constraints" => list.sort_by_key(|it| it.kind != "environment_prerequisite"),
        "commands" => {
            // General commands that passed often first, then one variant per
            // tool that targets the task's component.
            list.sort_by(|a, b| {
                let words = |i: &ContextItem| i.content.split_whitespace().count();
                b.session_count
                    .cmp(&a.session_count)
                    .then_with(|| words(a).cmp(&words(b)))
                    .then_with(|| a.content.cmp(&b.content))
            });
            let mut per_family: HashMap<String, usize> = HashMap::new();
            list.retain(|it| {
                let seen = per_family.entry(recipe_family(&it.content)).or_insert(0);
                *seen += 1;
                *seen == 1
            });
        }
        "files" => {
            let by_activity = |a: &&ContextItem, b: &&ContextItem| {
                b.session_count
                    .cmp(&a.session_count)
                    .then_with(|| a.content.cmp(&b.content))
            };
            let (related, mut central): (Vec<_>, Vec<_>) =
                list.into_iter().partition(|it| is_task_related(it));
            central.sort_by(by_activity);
            // A long tail of weak matches costs tokens and misleads.
            let floor = related.first().map_or(0.0, |best| best.score * 0.35);
            let related: Vec<&ContextItem> =
                related.into_iter().filter(|it| it.score >= floor).collect();
            let (n_related, n_central) = match ctx.confidence.as_str() {
                "high" => (cap, ORIENTATION_FILES),
                "medium" => (cap - 3, 3),
                // Weak matches are shown after the project's central files.
                _ => {
                    central.truncate(cap.saturating_sub(2));
                    central.extend(related.into_iter().take(2));
                    return central;
                }
            };
            let mut mixed: Vec<&ContextItem> = related
                .into_iter()
                .take(n_related.saturating_sub(if ctx.confidence == "high" {
                    ORIENTATION_FILES
                } else {
                    0
                }))
                .collect();
            mixed.extend(central.into_iter().take(n_central));
            return mixed;
        }
        "failures" | "memory" | "history" if !ctx.fallback_used => {
            list.retain(|it| is_task_related(it));
        }
        // Without evidence for the task, unrelated errors and old messages
        // would only distract.
        "failures" | "memory" | "history" | "outstanding" if ctx.task.is_some() => list.clear(),
        "failures" => list.retain(|it| it.session_count >= 3),
        _ => {}
    }
    list
}

fn assemble_from_context(ctx: RetrievedContext, query: &ContextQuery) -> AssembledHandoff {
    let target = query.budget.target_tokens();
    let candidate_count = ctx.items.len();
    let task_stems: HashSet<String> = ctx.query_terms.iter().map(|t| stem(t)).collect();

    let mut used_sets: Vec<HashSet<String>> = Vec::new();
    let mut stale_warnings: Vec<String> = Vec::new();

    let objective_text = if let Some(task) = &ctx.task {
        format!("Upcoming task: {task}")
    } else if let Some(last) = ctx
        .items
        .iter()
        .filter(|it| it.kind == "task_objective")
        .max_by(|a, b| a.timestamp.cmp(&b.timestamp))
        .map(|it| truncate_prose(&it.content, 240))
    {
        format!("No task specified. Last recorded objective: {last}")
    } else {
        "No task specified; conservative project-level handoff.".to_string()
    };
    let mut pool = target.saturating_sub(HEADER_RESERVE_TOKENS).max(24);
    let mut sections = vec![HandoffSection {
        kind: "objective".to_string(),
        title: "Objective".to_string(),
        entries: Vec::new(),
    }];
    // The task is the caller's own text, so repeating it is only worthwhile
    // when there is no task and the last objective is news.
    used_sets.push(token_set(&objective_text));
    if entry_cost(&objective_text) <= pool {
        pool -= entry_cost(&objective_text);
        sections[0].entries.push(HandoffEntry {
            item_kind: "objective".to_string(),
            text: objective_text,
            evidence_refs: Vec::new(),
            score: 0.0,
        });
    }

    // Two passes over the sections. Pass 1 spends each section's own share.
    // Pass 2 offers what is left, in priority order, to entries that did not
    // fit. A cursor per section keeps its entries in ranked order.
    let usable = pool;
    let mut queues: HashMap<&str, Vec<&ContextItem>> = HashMap::new();
    let mut chosen: HashMap<&str, Vec<HandoffEntry>> = HashMap::new();
    for spec in SECTION_SPECS {
        let cap = section_cap(spec.kind, target);
        let mut list = section_candidates(spec, &ctx, cap);
        list.retain(|item| keep_if_present(item, query, &mut stale_warnings));
        queues.insert(spec.kind, list);
    }
    for pass in 0..2 {
        for kind in SECTION_PRIORITY {
            let Some(spec) = SECTION_SPECS.iter().find(|s| s.kind == *kind) else {
                continue;
            };
            let cap = section_cap(spec.kind, target);
            let entries = chosen.entry(spec.kind).or_default();
            let mut allowance = if pass == 0 {
                (usable * spec.share / 100).min(pool)
            } else {
                pool
            };
            let queue = queues.remove(spec.kind).unwrap_or_default();
            let mut leftover: Vec<&ContextItem> = Vec::new();
            for item in queue {
                if entries.len() >= cap {
                    break;
                }
                let symbols = match (&query.project_root, item.kind.as_str()) {
                    (Some(root), "file_activity") => {
                        matching_symbols(&root.join(&item.content), &task_stems)
                    }
                    _ => Vec::new(),
                };
                let mut text = render_entry_text(item, &symbols);
                let set = token_set(&text);
                // `cargo test --release` and `cargo build --release` look
                // alike as word sets but are different commands.
                if item.kind != "verified_command"
                    && used_sets
                        .iter()
                        .any(|used| jaccard(used, &set) >= DEDUP_JACCARD_THRESHOLD)
                {
                    continue;
                }
                // Setup prerequisites prevent failed builds, so they may
                // exceed the section share, but never the whole budget.
                let limit = if item.kind == "environment_prerequisite" {
                    pool
                } else {
                    allowance
                };
                if entry_cost(&text) > limit {
                    let can_cut = pass == 1
                        && !is_protected(&item.kind)
                        && limit >= MIN_PROSE_TOKENS_TO_TRUNCATE;
                    if !can_cut {
                        leftover.push(item);
                        continue;
                    }
                    text = truncate_prose(&text, (limit - 2) * 4);
                }
                let cost = entry_cost(&text);
                if cost > pool {
                    leftover.push(item);
                    continue;
                }
                pool -= cost;
                allowance = allowance.saturating_sub(cost);
                used_sets.push(set);
                entries.push(HandoffEntry {
                    item_kind: item.kind.clone(),
                    text,
                    evidence_refs: item.evidence_refs.iter().take(4).cloned().collect(),
                    score: item.score,
                });
            }
            queues.insert(spec.kind, leftover);
        }
    }
    for spec in SECTION_SPECS {
        if let Some(entries) = chosen.remove(spec.kind).filter(|e| !e.is_empty()) {
            sections.push(HandoffSection {
                kind: spec.kind.to_string(),
                title: spec.title.to_string(),
                entries,
            });
        }
    }

    let mut handoff = AssembledHandoff {
        version: CONTEXT_RETRIEVAL_VERSION.to_string(),
        project_id: ctx.project_id,
        project_name: ctx.project_name.clone(),
        task: ctx.task.clone(),
        generated_at: Utc::now().to_rfc3339(),
        budget: query.budget.as_str().to_string(),
        budget_target_tokens: target,
        confidence: ctx.confidence.clone(),
        fallback_used: ctx.fallback_used,
        sections,
        stale_warnings,
        stats: AssemblyStats {
            candidate_count,
            selected_count: 0,
            omitted_count: 0,
            estimated_tokens: 0,
            token_estimate_note: TOKEN_ESTIMATE_NOTE.to_string(),
            evidence_refs: Vec::new(),
            stale_warning_count: 0,
            fallback_used: ctx.fallback_used,
        },
        markdown: String::new(),
    };
    // Headings and warnings also cost tokens, so check the rendered text.
    loop {
        finalize(&mut handoff);
        if handoff.stats.estimated_tokens <= target || !trim_one(&mut handoff) {
            return handoff;
        }
    }
}

/// Apply stale-file rules. Returns false when the item must be left out.
fn keep_if_present(item: &ContextItem, query: &ContextQuery, warnings: &mut Vec<String>) -> bool {
    if item.available_on_disk != Some(false) {
        let is_directory = item.kind == "file_activity"
            && query
                .project_root
                .as_ref()
                .is_some_and(|root| crate::wsl::is_dir(&root.join(&item.content)));
        return !is_directory;
    }
    let verb = if query.include_stale {
        "Stale file reference"
    } else {
        "Excluded stale file reference"
    };
    if warnings.len() < MAX_STALE_WARNINGS {
        warnings.push(format!(
            "{verb}: `{}` (missing on disk)",
            truncate_prose(&item.content, 120)
        ));
    }
    query.include_stale
}

/// Remove the least important entry. Returns false when only the objective,
/// the setup prerequisite and one command are left.
fn trim_one(handoff: &mut AssembledHandoff) -> bool {
    if handoff.stale_warnings.len() > 1 {
        handoff.stale_warnings.pop();
        return true;
    }
    for kind in SECTION_PRIORITY.iter().rev() {
        let Some(pos) = handoff.sections.iter().position(|s| s.kind == *kind) else {
            continue;
        };
        let entries = &mut handoff.sections[pos].entries;
        let keep = match *kind {
            "commands" => 1,
            "constraints" => entries
                .iter()
                .filter(|e| e.item_kind == "environment_prerequisite")
                .count(),
            _ => 0,
        };
        if entries.len() > keep {
            entries.pop();
            if entries.is_empty() {
                handoff.sections.remove(pos);
            }
            return true;
        }
    }
    false
}

/// Recompute the accounting and the Markdown from the current sections.
fn finalize(handoff: &mut AssembledHandoff) {
    let mut refs: Vec<String> = Vec::new();
    let mut selected = 0;
    for section in handoff.sections.iter().filter(|s| s.kind != "objective") {
        for entry in &section.entries {
            selected += 1;
            for r in &entry.evidence_refs {
                if refs.len() < MAX_EVIDENCE_REFS && !refs.contains(r) {
                    refs.push(r.clone());
                }
            }
        }
    }
    handoff.stats.evidence_refs = refs;
    handoff.stats.selected_count = selected;
    handoff.stats.omitted_count = handoff.stats.candidate_count.saturating_sub(selected);
    handoff.stats.stale_warning_count = handoff.stale_warnings.len();
    // The estimate is part of the rendered text; two rounds settle it.
    for _ in 0..2 {
        handoff.markdown = render_handoff_markdown(handoff);
        handoff.stats.estimated_tokens = handoff.markdown.chars().count().div_ceil(4);
    }
    handoff.markdown = render_handoff_markdown(handoff);
}

/// Render the handoff as deterministic Markdown from its sections.
/// Identical handoffs always render identical text. Evidence references are
/// in the structured result only; an agent cannot follow them.
pub fn render_handoff_markdown(handoff: &AssembledHandoff) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let mode = if !handoff.fallback_used {
        format!("task-aware retrieval ({} confidence)", handoff.confidence)
    } else if handoff.task.is_some() {
        "project-level fallback (little recorded evidence for this task)".to_string()
    } else {
        "project-level fallback (no task given)".to_string()
    };
    let _ = writeln!(out, "# Task handoff: {}", handoff.project_name);
    let _ = writeln!(
        out,
        "From recorded coding sessions. Verify before relying on it.\nMode: {mode}\nSize: ~{} of {} tokens (characters / 4, not provider-exact)",
        handoff.stats.estimated_tokens, handoff.budget_target_tokens
    );
    for section in handoff.sections.iter().filter(|s| !s.entries.is_empty()) {
        let _ = writeln!(out, "\n## {}", section.title);
        for entry in &section.entries {
            let _ = writeln!(out, "- {}", entry.text);
        }
    }
    if !handoff.stale_warnings.is_empty() {
        let _ = writeln!(out, "\n## Stale context warnings");
        for warning in &handoff.stale_warnings {
            let _ = writeln!(out, "- {warning}");
        }
    }
    out
}
