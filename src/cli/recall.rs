//! Unified offline recall across durable project memory, task-aware context
//! retrieval, and direct FTS5 transcript search.
//!
//! Everything here is deterministic and local. No network calls and no API
//! keys are required. Commands and resolutions are never truncated
//! mid-command: a command is either returned complete or not at all.

use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::context_retrieval::query::LocalRedactor;
use crate::context_retrieval::{
    name_stems, recorded_recipes, retrieve_context, ContextBudget, ContextQuery,
};
use crate::project_memory::{
    get_troubleshooting_resolutions, search_project_memory, FreshnessState, KnowledgeKind,
    KnowledgeRecord,
};

/// Share of the query's words a result must contain.
const MIN_QUERY_COVERAGE: f64 = 0.5;

pub const CLASSIFICATION_CONFIRMED_MEMORY: &str = "confirmed_memory";
pub const CLASSIFICATION_TROUBLESHOOTING_RECIPE: &str = "troubleshooting_recipe";
pub const CLASSIFICATION_VERIFIED_COMMAND: &str = "verified_command";
pub const CLASSIFICATION_DECISION: &str = "decision";
pub const CLASSIFICATION_TRANSCRIPT_MATCH: &str = "transcript_match";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallItem {
    /// One of `confirmed_memory`, `troubleshooting_recipe`,
    /// `verified_command`, `decision`, `transcript_match`.
    pub classification: String,
    pub title: String,
    /// Brief description or snippet (prose may be shortened at word bounds).
    pub snippet: String,
    /// Complete command or resolution. Never truncated mid-command.
    pub command: Option<String>,
    pub project_id: Option<i64>,
    pub project_name: Option<String>,
    pub session_id: Option<String>,
    pub timestamp: Option<String>,
    pub evidence_refs: Vec<String>,
    pub score: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallResponse {
    pub query: String,
    pub project_id: Option<i64>,
    pub limit: usize,
    pub generated_at: String,
    pub items: Vec<RecallItem>,
}

impl RecallResponse {
    /// Compact form for coding agents: what worked and when, without ids.
    pub fn format_brief(&self) -> String {
        use std::fmt::Write as _;
        if self.items.is_empty() {
            return "No matching record in earlier sessions.".to_string();
        }
        let mut out = String::new();
        for item in &self.items {
            let body = item.command.as_deref().unwrap_or(&item.snippet);
            let day = item
                .timestamp
                .as_deref()
                .and_then(|t| t.get(..10))
                .unwrap_or("date unknown");
            let _ = writeln!(
                out,
                "- {} ({day}): {}",
                item.title,
                truncate_prose(&body.split_whitespace().collect::<Vec<_>>().join(" "), 300)
            );
        }
        out
    }

    pub fn format_cli(&self) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let _ = writeln!(out, "Recall: \"{}\"", self.query);
        match self.project_id {
            Some(pid) => {
                let _ = writeln!(out, "Scope: project #{pid}");
            }
            None => {
                let _ = writeln!(out, "Scope: all projects");
            }
        }
        if self.items.is_empty() {
            let _ = writeln!(out, "No offline recall matches found.");
            return out;
        }
        for (idx, item) in self.items.iter().enumerate() {
            let _ = writeln!(
                out,
                "\n[{}] {} — {}",
                idx + 1,
                item.classification,
                item.title
            );
            if let Some(cmd) = &item.command {
                let _ = writeln!(out, "Command: {}", cmd);
            }
            if !item.snippet.trim().is_empty() {
                let _ = writeln!(out, "Snippet: {}", item.snippet);
            }
            let mut meta: Vec<String> = Vec::new();
            if let Some(name) = item.project_name.as_deref() {
                match item.project_id {
                    Some(pid) => meta.push(format!("{name} (#{pid})")),
                    None => meta.push(name.to_string()),
                }
            } else if let Some(pid) = item.project_id {
                meta.push(format!("project #{pid}"));
            }
            if let Some(sid) = item.session_id.as_deref() {
                meta.push(format!("session {sid}"));
            }
            if let Some(ts) = item.timestamp.as_deref() {
                meta.push(ts.to_string());
            }
            if !meta.is_empty() {
                let _ = writeln!(out, "Meta: {}", meta.join(" · "));
            }
            if !item.evidence_refs.is_empty() {
                let _ = writeln!(out, "Evidence: {}", item.evidence_refs.join(", "));
            }
        }
        out
    }
}

fn load_project_names(conn: &Connection) -> Result<BTreeMap<i64, String>> {
    let mut map = BTreeMap::new();
    if !crate::adapters::table_exists(conn, "projects")? {
        return Ok(map);
    }
    let mut stmt = conn.prepare("SELECT id, COALESCE(name,'') FROM projects")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (id, name) = row?;
        map.insert(id, name);
    }
    Ok(map)
}

fn truncate_prose(text: &str, max_chars: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_chars {
        return collapsed;
    }
    let mut head: String = collapsed.chars().take(max_chars).collect();
    if let Some(idx) = head.rfind(char::is_whitespace) {
        head.truncate(idx);
    }
    format!("{}...", head.trim_end())
}

fn session_from_refs(refs: &[String]) -> Option<String> {
    refs.iter().find_map(|r| {
        r.strip_prefix("session:")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    })
}

fn command_from_resolution(record: &KnowledgeRecord) -> Option<String> {
    let normalized = record.normalized_content.trim();
    if normalized.starts_with("failed_approach:") {
        return None;
    }
    if let Some((_, cmd)) = normalized.split_once(" => ") {
        let cmd = cmd.trim();
        if !cmd.is_empty() {
            return Some(cmd.to_string());
        }
    }
    None
}

fn memory_classification(kind: KnowledgeKind) -> &'static str {
    match kind {
        KnowledgeKind::TroubleshootingResolution => CLASSIFICATION_TROUBLESHOOTING_RECIPE,
        KnowledgeKind::ArchitecturalConstraint | KnowledgeKind::UserPreference => {
            CLASSIFICATION_DECISION
        }
        _ => CLASSIFICATION_CONFIRMED_MEMORY,
    }
}

fn memory_command(record: &KnowledgeRecord) -> Option<String> {
    if record.kind == KnowledgeKind::TroubleshootingResolution {
        return command_from_resolution(record);
    }
    if record.kind.is_command_recipe() {
        let display = record.display_content.trim();
        if !display.is_empty() && !display.contains('\n') {
            return Some(display.to_string());
        }
    }
    None
}

fn push_memory_item(
    items: &mut Vec<RecallItem>,
    names: &BTreeMap<i64, String>,
    record: &KnowledgeRecord,
    base_score: i64,
) {
    // "The next command that passed" is only useful when it builds, tests or
    // sets something up. `git status` after an error explains nothing.
    let resolution = if record.kind == KnowledgeKind::TroubleshootingResolution {
        let raw = command_from_resolution(record).unwrap_or_default();
        let found = recorded_recipes(&raw);
        if found.is_empty() {
            return;
        }
        Some(found.join(" && "))
    } else {
        None
    };
    if matches!(
        record.freshness_state,
        FreshnessState::Rejected | FreshnessState::Superseded
    ) {
        return;
    }
    // Failed approaches are recorded history, not usable recipes.
    if record.kind == KnowledgeKind::TroubleshootingResolution
        && record.normalized_content.starts_with("failed_approach:")
    {
        return;
    }
    let classification = memory_classification(record.kind).to_string();
    let is_sequence = resolution.is_some();
    let command = resolution.or_else(|| memory_command(record));
    let snippet = truncate_prose(&record.display_content, 240);
    let mut score = base_score;
    if record.freshness_state == FreshnessState::Confirmed && !is_sequence {
        score += 15;
    }
    if record.user_confirmation_state.as_str() == "confirmed" {
        score += 10;
    }
    score += record.evidence_count.min(5);
    let session_id = session_from_refs(&record.evidence_refs);
    let timestamp = record
        .last_confirmed_at
        .clone()
        .or_else(|| record.last_observed_at.clone())
        .or_else(|| Some(record.updated_at.clone()));
    items.push(RecallItem {
        classification,
        title: if is_sequence {
            // Order is observed; that this command fixed the error is not.
            "Next passing command after this error".to_string()
        } else {
            format!(
                "{} ({})",
                record.kind.as_str(),
                record.freshness_state.as_str()
            )
        },
        snippet,
        command,
        project_id: Some(record.canonical_project_id),
        project_name: names.get(&record.canonical_project_id).cloned(),
        session_id,
        timestamp,
        evidence_refs: record.evidence_refs.clone(),
        score,
    });
}

fn context_classification(kind: &str) -> &'static str {
    match kind {
        "verified_command" => CLASSIFICATION_VERIFIED_COMMAND,
        "constraint" | "environment_prerequisite" => CLASSIFICATION_DECISION,
        "project_memory" => CLASSIFICATION_CONFIRMED_MEMORY,
        _ => CLASSIFICATION_TRANSCRIPT_MATCH,
    }
}

fn context_command(kind: &str, content: &str) -> Option<String> {
    match kind {
        "verified_command" | "observed_command" | "failed_command" | "environment_prerequisite" => {
            let trimmed = content.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        _ => None,
    }
}

fn parse_json_command(content: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(content.trim()).ok()?;
    for key in ["command", "cmd", "script", "command_line", "shell_command"] {
        if let Some(s) = v.get(key).and_then(|x| x.as_str()) {
            if !s.trim().is_empty() {
                return Some(s.trim().to_string());
            }
        }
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
    None
}

fn command_from_event_content(content: &str) -> Option<String> {
    if let Some(cmd) = parse_json_command(content) {
        return Some(cmd);
    }
    if content.trim_start().starts_with('{') {
        return None;
    }
    let first_line = content.lines().next().unwrap_or("").trim();
    if first_line.is_empty() {
        None
    } else {
        Some(first_line.to_string())
    }
}

fn is_shell_tool_name(tool: &str) -> bool {
    let t = tool.to_ascii_lowercase();
    t.contains("bash")
        || t.contains("shell")
        || t.contains("exec")
        || t.contains("terminal")
        || t.contains("command")
        || t.contains("powershell")
}

fn build_fts_match(query: &str) -> Option<String> {
    let mut terms: Vec<String> = Vec::new();
    for term in crate::context_retrieval::tokenize(query) {
        let t = term.trim();
        if t.is_empty() {
            continue;
        }
        let quoted = format!("\"{}\"", t.replace('"', "\"\""));
        if !terms.contains(&quoted) {
            terms.push(quoted);
        }
        if terms.len() >= 12 {
            break;
        }
    }
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" OR "))
    }
}

struct FtsRow {
    event_id: i64,
    session_id: String,
    timestamp: Option<String>,
    #[allow(dead_code)]
    role: String,
    event_type: String,
    tool_name: String,
    project_id: Option<i64>,
    project_name: Option<String>,
    snippet: String,
    content: String,
}

fn search_events_fts(
    conn: &Connection,
    project_id: Option<i64>,
    match_expr: &str,
    limit: usize,
) -> Result<Vec<FtsRow>> {
    if !crate::adapters::table_exists(conn, "events_fts")? {
        return Ok(Vec::new());
    }
    let has_identity = crate::adapters::table_exists(conn, "project_identity")?;
    let canonical_expr = if has_identity {
        "COALESCE(pi.canonical_project_id, s.project_id)"
    } else {
        "s.project_id"
    };
    let identity_join = if has_identity {
        "LEFT JOIN project_identity pi ON pi.project_id = s.project_id"
    } else {
        ""
    };
    let sql = format!(
        "SELECT e.id, e.session_id, e.timestamp, COALESCE(e.role,''), COALESCE(e.event_type,''),
                COALESCE(e.tool_name,''), {canonical_expr}, COALESCE(p.name,''),
                snippet(events_fts, 0, '[', ']', '...', 24), COALESCE(e.content,'')
         FROM events_fts
         JOIN events e ON e.id = events_fts.rowid
         JOIN sessions s ON s.id = e.session_id
         {identity_join}
         LEFT JOIN projects p ON p.id = {canonical_expr}
         WHERE events_fts MATCH ?1
           AND (e.role = 'user' OR e.event_type = 'tool_use')
           AND (?3 IS NULL OR {canonical_expr} = ?3)
         ORDER BY rank
         LIMIT ?2"
    );
    let mut stmt = conn.prepare(&sql)?;
    let limit_i64 = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
    let rows = stmt.query_map(params![match_expr, limit_i64, project_id], |r| {
        Ok(FtsRow {
            event_id: r.get(0)?,
            session_id: r.get(1)?,
            timestamp: r.get(2)?,
            role: r.get(3)?,
            event_type: r.get(4)?,
            tool_name: r.get(5)?,
            project_id: r.get(6)?,
            project_name: r.get(7)?,
            snippet: r.get(8)?,
            content: r.get(9)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

/// Run unified offline recall.
///
/// * `project_id = Some(id)` scopes memory + troubleshooting + retrieved
///   context to that project (alias ids resolve to the canonical project).
/// * `project_id = None` searches project memory across all projects and also
///   runs a direct FTS5 transcript search across all indexed events.
pub fn run_recall(
    conn: &Connection,
    project_id: Option<i64>,
    query: &str,
    limit: usize,
) -> Result<RecallResponse> {
    let query = query.trim();
    let limit = limit.max(1);
    let names = load_project_names(conn)?;
    let mut items: Vec<RecallItem> = Vec::new();

    if !query.is_empty() {
        // 1. Durable project memory (confirmed recipes, constraints, etc.).
        let memory_hits =
            search_project_memory(conn, project_id, query, &[], limit.saturating_mul(3))?;
        for record in &memory_hits {
            let base = if record.kind == KnowledgeKind::TroubleshootingResolution {
                95
            } else if record.kind.is_command_recipe() {
                100
            } else if matches!(
                record.kind,
                KnowledgeKind::ArchitecturalConstraint | KnowledgeKind::UserPreference
            ) {
                85
            } else {
                80
            };
            push_memory_item(&mut items, &names, record, base);
        }

        // 2. Troubleshooting resolutions (failure -> successful recovery).
        let recipes =
            get_troubleshooting_resolutions(conn, project_id, query, limit.saturating_mul(2))?;
        for record in &recipes {
            push_memory_item(&mut items, &names, record, 92);
        }

        // 3. Task-aware context retrieval when scoped to one project.
        if let Some(pid) = project_id {
            let ctx_query = ContextQuery {
                project_id: pid,
                task: Some(query.to_string()),
                source_session_id: None,
                relevant_paths: Vec::new(),
                branch: None,
                budget: ContextBudget::Standard,
                include_stale: false,
                project_root: None,
            };
            if let Ok(ctx) = retrieve_context(conn, &ctx_query) {
                let top = limit.saturating_mul(4);
                for (rank, item) in ctx.items.into_iter().enumerate() {
                    // A required build setup is always considered: it is the
                    // usual answer to a missing tool.
                    let is_setup = item.kind == "environment_prerequisite";
                    if rank >= top && !is_setup {
                        continue;
                    }
                    if item.kind == "project_memory" {
                        // Already covered by project memory search above.
                        continue;
                    }
                    let classification = context_classification(&item.kind).to_string();
                    let base = if is_setup {
                        110
                    } else {
                        match classification.as_str() {
                            CLASSIFICATION_VERIFIED_COMMAND => 90,
                            CLASSIFICATION_DECISION => 82,
                            _ => 55,
                        }
                    };
                    let score = base + (item.score.min(20.0) as i64);
                    items.push(RecallItem {
                        classification,
                        title: if item.title.trim().is_empty() {
                            item.kind.clone()
                        } else {
                            item.title.clone()
                        },
                        snippet: truncate_prose(&item.content, 240),
                        command: context_command(&item.kind, &item.content),
                        project_id: Some(item.project_id),
                        project_name: names.get(&item.project_id).cloned(),
                        session_id: item.session_id.clone(),
                        timestamp: item.timestamp.clone(),
                        evidence_refs: item.evidence_refs.clone(),
                        score,
                    });
                }
            }
        }

        // 4. Direct FTS5 transcript search.
        {
            if let Some(match_expr) = build_fts_match(query) {
                let project_id = project_id
                    .map(|id| crate::project_memory::canonical_project_id(conn, id))
                    .transpose()?;
                let rows =
                    search_events_fts(conn, project_id, &match_expr, limit.saturating_mul(8))?;
                // Transcript text is raw, so secrets are removed before any
                // of it is shown or handed to an agent.
                let mut redactor = LocalRedactor::new("");
                for (idx, mut row) in rows.into_iter().enumerate() {
                    row.snippet = redactor.redact(&row.snippet);
                    row.content = redactor.redact(&row.content);
                    let is_tool = row.event_type == "tool_use";
                    let command = if is_tool {
                        if is_shell_tool_name(&row.tool_name) {
                            command_from_event_content(&row.content)
                        } else {
                            None
                        }
                    } else {
                        None
                    };
                    if is_tool && command.is_none() {
                        // Non-shell tool calls (file edits/reads) are not commands.
                        continue;
                    }
                    let snippet = if is_tool {
                        command
                            .clone()
                            .map(|c| truncate_prose(&c, 240))
                            .unwrap_or_else(|| truncate_prose(&row.snippet, 240))
                    } else {
                        truncate_prose(&row.snippet, 240)
                    };
                    let title = if is_tool {
                        if row.tool_name.trim().is_empty() {
                            "Historical command".to_string()
                        } else {
                            format!("Historical command ({})", row.tool_name.trim())
                        }
                    } else {
                        "Historical objective / decision".to_string()
                    };
                    items.push(RecallItem {
                        classification: CLASSIFICATION_TRANSCRIPT_MATCH.to_string(),
                        title,
                        snippet,
                        command,
                        project_id: row.project_id,
                        project_name: row.project_name.clone(),
                        session_id: Some(row.session_id.clone()),
                        timestamp: row.timestamp.clone(),
                        evidence_refs: vec![format!("event:{}", row.event_id)],
                        score: 60_i64.saturating_sub(idx as i64),
                    });
                }
            }
        }
    }

    // Keep only results that actually talk about the query. Ranking bonuses
    // such as "confirmed" must never carry an unrelated entry into the answer.
    let wanted = name_stems(query);
    if !wanted.is_empty() {
        let coverage = |item: &RecallItem| {
            let text = format!(
                "{} {} {}",
                item.title,
                item.snippet,
                item.command.as_deref().unwrap_or("")
            );
            name_stems(&text).intersection(&wanted).count() as f64 / wanted.len() as f64
        };
        items.retain(|item| coverage(item) >= MIN_QUERY_COVERAGE);
        for item in &mut items {
            item.score += (coverage(item) * 40.0) as i64;
        }
    }

    // Deduplicate by classification + canonical content (command when present).
    items.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| b.timestamp.cmp(&a.timestamp))
            .then_with(|| a.classification.cmp(&b.classification))
    });
    let mut seen: Vec<String> = Vec::new();
    let mut deduped: Vec<RecallItem> = Vec::new();
    for item in items {
        let content_key = item
            .command
            .clone()
            .unwrap_or_else(|| item.snippet.clone())
            .to_ascii_lowercase();
        let key = format!("{}|{}", item.classification, content_key);
        if seen.iter().any(|existing| existing == &key) {
            continue;
        }
        seen.push(key);
        deduped.push(item);
        if deduped.len() >= limit {
            break;
        }
    }

    Ok(RecallResponse {
        query: query.to_string(),
        project_id,
        limit,
        generated_at: Utc::now().to_rfc3339(),
        items: deduped,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrelated_confirmed_entries_are_not_returned() {
        let conn = crate::context_retrieval::tests::seeded_db();
        let none = run_recall(&conn, Some(1), "kubernetes ingress certificate", 5).unwrap();
        assert!(none.items.is_empty(), "{:?}", none.items);
        assert!(none.format_brief().starts_with("No matching record"));
    }

    #[test]
    fn missing_linker_finds_the_build_setup() {
        let conn = crate::context_retrieval::tests::seeded_db();
        let found = run_recall(&conn, Some(1), "link.exe not found", 5).unwrap();
        assert!(found.format_brief().contains("vcvars64.bat"));
        for item in &found.items {
            assert_eq!(item.project_id, Some(1));
        }
    }
}
