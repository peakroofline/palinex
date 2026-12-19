//! Budget-aware assembly of a task handoff from retrieved context items.
//!
//! Selection is strictly token-budgeted (`Compact` ~450, `Standard`
//! ~1000, `Detailed` ~2200, `ExplicitTokens(n)` heuristic tokens). Commands,
//! paths, constraints and code symbols are included complete or skipped
//! entirely: executable guidance is never cut mid-string. Semantically
//! equivalent statements are deduplicated with deterministic token-set
//! Jaccard similarity, and one fact never repeats across sections.

use anyhow::Result;
use chrono::Utc;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

use super::query::{tokenize, ContextQuery, RetrievedContext};
use super::CONTEXT_RETRIEVAL_VERSION;

/// Heuristic token estimate note. Estimates are rendered-character counts
/// divided by 4; they are not provider-exact.
pub const TOKEN_ESTIMATE_NOTE: &str =
    "Heuristic estimate (rendered characters / 4); not provider-exact.";

const HEADER_RESERVE_TOKENS: usize = 110;
const MAX_STALE_WARNINGS: usize = 6;
const MAX_EVIDENCE_REFS: usize = 24;
const DEDUP_JACCARD_THRESHOLD: f64 = 0.75;
const MIN_PROSE_TOKENS_TO_TRUNCATE: usize = 16;
const MIN_BUDGET_FOR_EVIDENCE_REFS: usize = 600;
const MIN_BUDGET_FOR_COMMAND_RESERVE: usize = 350;
const MAX_SECTION_ENTRIES: usize = 16;
const TASK_AWARE_FILES_CAP_STANDARD: usize = 10;
const TASK_AWARE_FILES_CAP_COMPACT: usize = 8;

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

/// Kind of item each section collects, in priority order.
const SECTION_SPECS: &[(&str, &str, &[&str])] = &[
    (
        "constraints",
        "Constraints & environment prerequisites",
        &["constraint", "environment_prerequisite"],
    ),
    ("commands", "Verification commands", &["verified_command"]),
    ("files", "Relevant files", &["file_activity"]),
    (
        "failures",
        "Known failures & recoveries",
        &["failed_command", "error_recovery", "recurring_error"],
    ),
    (
        "history",
        "Related history",
        &["task_objective", "event_evidence", "assistant_note"],
    ),
    (
        "instructions",
        "Project instructions",
        &["instruction_file"],
    ),
    ("memory", "Project memory", &["project_memory"]),
    ("outstanding", "Outstanding work", &["unresolved_work"]),
    (
        "observations",
        "Observed commands (not verification commands)",
        &["observed_command"],
    ),
];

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

fn top_reason(kind_specific: &[String]) -> Option<String> {
    kind_specific
        .iter()
        .find(|r| !r.starts_with("base weight"))
        .cloned()
}

fn render_entry_text(
    kind: &str,
    content: &str,
    session_count: usize,
    outcome: Option<&str>,
    show_reason: bool,
    reasons: &[String],
) -> String {
    let mut text = match kind {
        "environment_prerequisite" => format!(
            "Environment prerequisite (confirmed in {session_count} independent sessions): `{content}`"
        ),
        "verified_command" => {
            format!("`{content}` — confirmed success ({session_count} session(s))")
        }
        "observed_command" => {
            if outcome == Some("confirmed_success") {
                format!("`{content}` — observed, confirmed success ({session_count} session(s))")
            } else {
                format!("`{content}` — observed only, outcome unconfirmed ({session_count} session(s))")
            }
        }
        "failed_command" => {
            format!("`{content}` — confirmed failure recorded ({session_count} session(s))")
        }
        "error_recovery" => format!("{content} ({session_count} session(s))"),
        "recurring_error" => format!("{content} ({session_count} session(s))"),
        "file_activity" => format!("`{content}` — active in {session_count} session(s)"),
        "instruction_file" => format!("Indexed project instruction file: {content}"),
        "assistant_note" => format!("Unverified assistant note: {content}"),
        _ => content.to_string(),
    };
    if show_reason {
        if let Some(reason) = top_reason(reasons) {
            text.push_str(" — (");
            text.push_str(&reason);
            text.push(')');
        }
    }
    text
}

/// Assemble a budgeted task handoff for the given query. Retrieves context
/// internally; the result never contains evidence from other projects and
/// never truncates commands mid-string.
pub fn assemble_task_handoff(conn: &Connection, query: &ContextQuery) -> Result<AssembledHandoff> {
    let ctx = super::query::retrieve_context(conn, query)?;
    Ok(assemble_from_context(ctx, query))
}

fn assemble_from_context(ctx: RetrievedContext, query: &ContextQuery) -> AssembledHandoff {
    let target = query.budget.target_tokens();
    let show_reasons = query.budget == super::query::ContextBudget::Detailed;
    let candidate_count = ctx.items.len();

    let mut remaining = target.saturating_sub(HEADER_RESERVE_TOKENS).max(24);
    let mut used_sets: Vec<HashSet<String>> = Vec::new();
    let mut evidence_refs: Vec<String> = Vec::new();
    let mut stale_warnings: Vec<String> = Vec::new();
    let mut candidate_selected = 0usize;
    let mut sections: Vec<HandoffSection> = Vec::new();

    // Objective section first; its text participates in dedup so history
    // does not repeat the objective.
    let objective_text = if let Some(task) = &ctx.task {
        format!("Upcoming task: {task}")
    } else if let Some(last) = ctx
        .items
        .iter()
        .find(|it| it.kind == "task_objective")
        .map(|it| it.content.clone())
    {
        format!("No task specified. Last recorded objective: {last}")
    } else {
        "No task specified; conservative project-level handoff.".to_string()
    };
    let obj_cost = entry_cost(&objective_text);
    let mut objective_entries = Vec::new();
    if obj_cost <= remaining {
        objective_entries.push(HandoffEntry {
            item_kind: "objective".to_string(),
            text: objective_text.clone(),
            evidence_refs: Vec::new(),
            score: 0.0,
        });
        used_sets.push(token_set(&objective_text));
        remaining = remaining.saturating_sub(obj_cost);
    }
    sections.push(HandoffSection {
        kind: "objective".to_string(),
        title: "Objective".to_string(),
        entries: objective_entries,
    });

    // Reserve budget for the top verification commands so earlier sections
    // (constraints) cannot consume the whole budget before the commands
    // section is reached. Skipped for tiny budgets.
    let mut commands_reserve = 0usize;
    if target >= MIN_BUDGET_FOR_COMMAND_RESERVE {
        for item in ctx
            .items
            .iter()
            .filter(|it| it.kind == "verified_command")
            .take(2)
        {
            let text = render_entry_text(
                &item.kind,
                &item.content,
                item.session_count,
                item.outcome.as_deref(),
                show_reasons,
                &item.ranking_reasons,
            );
            commands_reserve += entry_cost(&text);
        }
    }
    let mut reserve_active = commands_reserve > 0;

    for (section_kind, title, kinds) in SECTION_SPECS {
        if *section_kind == "commands" {
            // The commands section consumes the reserved tokens itself.
            reserve_active = false;
        }
        let mut entries: Vec<HandoffEntry> = Vec::new();
        let mut candidates: Vec<&super::query::ContextItem> = ctx
            .items
            .iter()
            .filter(|it| kinds.contains(&it.kind.as_str()))
            .collect();
        if *section_kind == "constraints" {
            // Environment prerequisites are emitted before generic
            // constraints (stable partition preserves ranked order).
            candidates.sort_by_key(|it| {
                if it.kind == "environment_prerequisite" {
                    0u8
                } else {
                    1u8
                }
            });
        }
        // In task-aware mode keep the files section tight so unrelated
        // project-wide files do not drown out task-relevant files.
        let section_cap = if *section_kind == "files"
            && !ctx.fallback_used
            && query.budget != super::query::ContextBudget::Detailed
        {
            if target >= 800 {
                TASK_AWARE_FILES_CAP_STANDARD
            } else {
                TASK_AWARE_FILES_CAP_COMPACT
            }
        } else {
            MAX_SECTION_ENTRIES
        };
        for item in candidates {
            if entries.len() >= section_cap {
                break;
            }
            // Stale file handling: exclude missing files unless requested.
            if item.available_on_disk == Some(false) {
                if !query.include_stale {
                    let warning = format!(
                        "Excluded stale file reference: `{}` (missing on disk)",
                        truncate_prose(&item.content, 120)
                    );
                    if stale_warnings.len() < MAX_STALE_WARNINGS
                        && !stale_warnings.contains(&warning)
                    {
                        stale_warnings.push(warning);
                    }
                    continue;
                }
                let warning = format!(
                    "Stale file reference: `{}` (missing on disk)",
                    truncate_prose(&item.content, 120)
                );
                if stale_warnings.len() < MAX_STALE_WARNINGS && !stale_warnings.contains(&warning) {
                    stale_warnings.push(warning);
                }
            } else if item.stale && item.available_on_disk == Some(true) {
                let warning = format!(
                    "File `{}` changed on disk after the recorded evidence",
                    truncate_prose(&item.content, 120)
                );
                if stale_warnings.len() < MAX_STALE_WARNINGS && !stale_warnings.contains(&warning) {
                    stale_warnings.push(warning);
                }
            }

            let mut text = render_entry_text(
                &item.kind,
                &item.content,
                item.session_count,
                item.outcome.as_deref(),
                show_reasons,
                &item.ranking_reasons,
            );
            // Semantic dedup: token-set Jaccard against every already
            // selected statement (across all sections).
            let set = token_set(&text);
            let duplicate = used_sets
                .iter()
                .any(|used| jaccard(used, &set) >= DEDUP_JACCARD_THRESHOLD);
            if duplicate {
                continue;
            }
            // While the command reserve is active, keep tokens back for the
            // top verification commands. Environment prerequisites are
            // exempt: they are authoritative project-wide facts.
            let available = if reserve_active && item.kind != "environment_prerequisite" {
                remaining.saturating_sub(commands_reserve)
            } else {
                remaining
            };
            let cost = entry_cost(&text);
            if is_protected(&item.kind) {
                // Complete or skipped: never cut a command, path or
                // constraint mid-string.
                if cost > available {
                    continue;
                }
            } else if cost > available {
                // Prose may be shortened, but only at whitespace bounds and
                // only when a meaningful amount of budget remains.
                if available < MIN_PROSE_TOKENS_TO_TRUNCATE {
                    continue;
                }
                let max_chars = available.saturating_sub(2).saturating_mul(4);
                text = truncate_prose(&text, max_chars);
                if entry_cost(&text) > available {
                    continue;
                }
            }
            remaining = remaining.saturating_sub(entry_cost(&text));
            used_sets.push(token_set(&text));
            for r in &item.evidence_refs {
                if evidence_refs.len() < MAX_EVIDENCE_REFS && !evidence_refs.contains(r) {
                    evidence_refs.push(r.clone());
                }
            }
            entries.push(HandoffEntry {
                item_kind: item.kind.clone(),
                text,
                evidence_refs: item.evidence_refs.iter().take(4).cloned().collect(),
                score: item.score,
            });
            candidate_selected += 1;
        }
        if !entries.is_empty() {
            sections.push(HandoffSection {
                kind: section_kind.to_string(),
                title: title.to_string(),
                entries,
            });
        }
    }

    let generated_at = Utc::now().to_rfc3339();
    let mut handoff = AssembledHandoff {
        version: CONTEXT_RETRIEVAL_VERSION.to_string(),
        project_id: ctx.project_id,
        project_name: ctx.project_name.clone(),
        task: ctx.task.clone(),
        generated_at,
        budget: query.budget.as_str().to_string(),
        budget_target_tokens: target,
        fallback_used: ctx.fallback_used,
        sections,
        stale_warnings,
        stats: AssemblyStats {
            candidate_count,
            selected_count: candidate_selected,
            omitted_count: candidate_count.saturating_sub(candidate_selected),
            estimated_tokens: 0,
            token_estimate_note: TOKEN_ESTIMATE_NOTE.to_string(),
            evidence_refs,
            stale_warning_count: 0,
            fallback_used: ctx.fallback_used,
        },
        markdown: String::new(),
    };
    handoff.stats.stale_warning_count = handoff.stale_warnings.len();
    // Iterate the estimate/render pair to a stable fixpoint: the estimate
    // line itself is part of the rendered length.
    let mut probe = render_handoff_markdown(&handoff);
    for _ in 0..3 {
        handoff.stats.estimated_tokens = probe.chars().count().div_ceil(4);
        let next = render_handoff_markdown(&handoff);
        if next.chars().count() == probe.chars().count() {
            probe = next;
            break;
        }
        probe = next;
    }
    handoff.stats.estimated_tokens = probe.chars().count().div_ceil(4);
    handoff.markdown = render_handoff_markdown(&handoff);
    handoff
}

/// Render the handoff as deterministic Markdown from its sections.
/// Identical handoffs always render identical text.
pub fn render_handoff_markdown(handoff: &AssembledHandoff) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Task handoff: {} (#{})",
        handoff.project_name, handoff.project_id
    );
    match handoff.task.as_deref() {
        Some(task) => {
            let _ = writeln!(out, "Task: {task}");
        }
        None => {
            let _ = writeln!(out, "Task: (none)");
        }
    }
    let mode = if handoff.fallback_used {
        "project-level fallback (task evidence weak or absent)"
    } else {
        "task-aware retrieval"
    };
    let _ = writeln!(out, "Mode: {mode}");
    let _ = writeln!(
        out,
        "Budget: {} (~{} tokens) | Generated: {}",
        handoff.budget, handoff.budget_target_tokens, handoff.generated_at
    );
    let _ = writeln!(
        out,
        "Token estimate: {} (heuristic: {})",
        handoff.stats.estimated_tokens, "rendered characters / 4, not provider-exact"
    );
    for section in &handoff.sections {
        let _ = writeln!(out, "\n## {}", section.title);
        if section.entries.is_empty() {
            let _ = writeln!(out, "- None recorded.");
            continue;
        }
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
    if !handoff.stats.evidence_refs.is_empty()
        && handoff.budget_target_tokens >= MIN_BUDGET_FOR_EVIDENCE_REFS
    {
        let refs: Vec<&str> = handoff
            .stats
            .evidence_refs
            .iter()
            .take(12)
            .map(|r| r.as_str())
            .collect();
        let _ = writeln!(out, "\n## Evidence refs\n{}", refs.join(", "));
    }
    let _ = writeln!(
        out,
        "\nSelection: {} candidate(s), {} selected, {} omitted. Fallback used: {}.",
        handoff.stats.candidate_count,
        handoff.stats.selected_count,
        handoff.stats.omitted_count,
        handoff.fallback_used
    );
    out
}
