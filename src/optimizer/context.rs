//! Deterministic project context analysis and evidence selection.

use anyhow::Result;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

use crate::redaction::RedactionReport;

use super::{
    now_rfc3339, project_scope_clause, redact_evidence_bundle, resolve_project, truncate_chars,
    ArtifactType, EvidenceBundle, EvidenceCounts, EvidenceItem, ProjectInfo, TokenBudget,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recommendation {
    pub id: String,
    pub rank: usize,
    pub artifact_type: String,
    pub title: String,
    pub reason: String,
    pub priority: String,
    pub score: i64,
    pub evidence_counts: EvidenceCounts,
    pub estimated_token_overhead: usize,
    pub recommended_token_budget: String,
    pub target_path: String,
    pub evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectOptimizationAnalysis {
    pub generated_at: String,
    pub project: ProjectInfo,
    pub counts: EvidenceCounts,
    pub evidence: EvidenceBundle,
    pub redaction: RedactionReport,
    pub recommendations: Vec<Recommendation>,
    pub existing_artifacts: i64,
}

#[derive(Debug, Default)]
struct ReadAgg {
    display: String,
    count: i64,
    sessions: BTreeSet<String>,
    event_ids: Vec<i64>,
    last_observed: Option<String>,
}

#[derive(Debug, Default)]
struct ErrorAgg {
    count: i64,
    sessions: BTreeSet<String>,
    event_ids: Vec<i64>,
    tools: BTreeSet<String>,
    sample: String,
    last_observed: Option<String>,
}

#[derive(Debug, Default)]
struct CommandAgg {
    display: String,
    count: i64,
    sessions: BTreeSet<String>,
    event_ids: Vec<i64>,
    last_observed: Option<String>,
}

#[derive(Debug, Clone)]
struct CorrectionItem {
    session_id: String,
    event_id: i64,
    intent: String,
    snippet: String,
}

#[derive(Debug, Clone)]
struct SessionRow {
    id: String,
    source_name: String,
    title: Option<String>,
    started_at: Option<String>,
    ended_at: Option<String>,
    error_signals: i64,
}

fn push_limited_event(ids: &mut Vec<i64>, id: i64, limit: usize) {
    if ids.len() < limit && !ids.contains(&id) {
        ids.push(id);
    }
}

fn max_ts(current: &mut Option<String>, candidate: Option<&str>) {
    if let Some(candidate) = candidate {
        let candidate = candidate.trim();
        if candidate.is_empty() {
            return;
        }
        if current
            .as_ref()
            .map(|v| candidate > v.as_str())
            .unwrap_or(true)
        {
            *current = Some(candidate.to_string());
        }
    }
}

fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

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
    let normalized = raw.trim().replace('\\', "/");
    let root_norm = project_root.trim().replace('\\', "/");
    let root_trim = root_norm.trim_end_matches('/');
    let display = if !root_trim.is_empty() {
        let lower = normalized.to_ascii_lowercase();
        let root_lower = root_trim.to_ascii_lowercase();
        if lower == root_lower {
            ".".to_string()
        } else if lower.starts_with(&(root_lower + "/")) {
            normalized
                .chars()
                .skip(root_trim.chars().count() + 1)
                .collect()
        } else {
            normalized.trim_start_matches("./").to_string()
        }
    } else {
        normalized.trim_start_matches("./").to_string()
    };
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
    t.contains("read") || t.contains("view_file") || t.contains("open_file") || t == "cat"
}

fn is_shell_tool(tool: &str) -> bool {
    let t = tool.to_ascii_lowercase();
    t.contains("bash")
        || t.contains("shell")
        || t.contains("exec")
        || t.contains("terminal")
        || t.contains("run_command")
        || t == "command"
}

fn normalize_command(cmd: &str) -> String {
    collapse_whitespace(cmd)
}

fn display_command(cmd: &str) -> String {
    truncate_chars(&normalize_command(cmd), 160)
}

fn classify_error_signature(content: &str) -> &'static str {
    let lower = content.to_ascii_lowercase();
    if lower.trim().is_empty() {
        return "Empty error result";
    }
    if lower.contains("user rejected")
        || lower.contains("tool use was rejected")
        || lower.contains("request interrupted")
        || lower.contains("operation was aborted")
    {
        return "User rejected or interrupted";
    }
    if lower.contains("permission denied") || lower.contains("eacces") {
        return "Permission denied";
    }
    if lower.contains("command not found") || lower.contains("is not recognized as an internal") {
        return "Command not found";
    }
    if lower.contains("no module named")
        || lower.contains("cannot find module")
        || lower.contains("module not found")
        || lower.contains("could not resolve")
    {
        return "Missing module or dependency";
    }
    if lower.contains("no such file")
        || lower.contains("enoent")
        || lower.contains("file not found")
    {
        return "File not found";
    }
    if lower.contains("syntaxerror") || lower.contains("syntax error") {
        return "Syntax error";
    }
    if lower.contains("typeerror") || lower.contains("type error") || lower.contains("ts2") {
        return "Type error";
    }
    if lower.contains("assertionerror")
        || lower.contains("assertion failed")
        || lower.contains("test failed")
        || lower.contains("tests failed")
        || lower.contains("failing tests")
    {
        return "Test failure";
    }
    if lower.contains("compilation error")
        || lower.contains("could not compile")
        || lower.contains("borrow checker")
        || lower.contains("error[e")
    {
        return "Compilation failure";
    }
    if lower.contains("timed out") || lower.contains("timeout") {
        return "Timeout";
    }
    if lower.contains("connection refused")
        || lower.contains("dns")
        || lower.contains("network")
        || lower.contains("failed to connect")
    {
        return "Network failure";
    }
    if lower.contains("merge conflict") || lower.contains("conflict (content)") {
        return "Git merge conflict";
    }
    if lower.contains("exited with code")
        || lower.contains("exit code")
        || lower.contains("exit status")
    {
        return "Non-zero exit status";
    }
    "Other tool error"
}

fn manifest_summary(project: &ProjectInfo, manifest: &str) -> String {
    let path = std::path::Path::new(&project.root_path).join(manifest);
    let mut details = Vec::new();
    if let Some(language) = project.primary_language.as_deref() {
        details.push(language.to_string());
    }
    if let Ok(meta) = std::fs::metadata(&path) {
        details.push(format!("{} bytes", meta.len()));
        if let Ok(content) = std::fs::read_to_string(&path) {
            let snippet = truncate_chars(&content, 16_000);
            let package = match manifest {
                "Cargo.toml" | "pyproject.toml" => snippet.lines().find_map(|line| {
                    let line = line.trim();
                    let rest = line.strip_prefix("name")?.trim_start().strip_prefix('=')?;
                    Some(rest.trim().trim_matches('"').trim_matches('\'').to_string())
                }),
                "package.json" => serde_json::from_str::<serde_json::Value>(&snippet)
                    .ok()
                    .and_then(|v| v.get("name").and_then(|n| n.as_str()).map(str::to_string)),
                "go.mod" => snippet
                    .lines()
                    .find_map(|line| line.trim().strip_prefix("module ").map(str::trim))
                    .map(str::to_string),
                _ => None,
            };
            if let Some(package) = package.filter(|p| !p.is_empty()) {
                details.push(format!("package {package}"));
            }
        }
    }
    if details.is_empty() {
        format!("Project manifest: {manifest}")
    } else {
        format!("Project manifest: {manifest} ({})", details.join(", "))
    }
}

/// Select deterministic, bounded evidence for a project. Counts always describe
/// the full scoped history; list items contain the highest-signal examples.
pub fn select_project_evidence(conn: &Connection, project: &ProjectInfo) -> Result<EvidenceBundle> {
    let has_identity = crate::adapters::table_exists(conn, "project_identity")?;
    let has_metadata = crate::adapters::table_exists(conn, "event_metadata")?;
    let has_metrics = crate::adapters::table_exists(conn, "session_intervention_metrics")?;
    let scope = project_scope_clause("s", has_identity);

    let mut sessions: BTreeMap<String, SessionRow> = BTreeMap::new();
    {
        let sql = format!(
            "SELECT s.id, s.source_name, s.title, s.started_at, s.ended_at, s.error_signals
             FROM sessions s
             WHERE {scope}
             ORDER BY COALESCE(s.started_at, '') ASC, s.id ASC"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![project.id], |r| {
            Ok(SessionRow {
                id: r.get(0)?,
                source_name: r.get(1)?,
                title: r.get(2)?,
                started_at: r.get(3)?,
                ended_at: r.get(4)?,
                error_signals: r.get::<_, i64>(5)?,
            })
        })?;
        for row in rows {
            let row = row?;
            sessions.insert(row.id.clone(), row);
        }
    }

    let events_scanned: i64 = {
        let sql = format!(
            "SELECT COUNT(*)
             FROM events e JOIN sessions s ON s.id = e.session_id
             WHERE {scope}"
        );
        conn.query_row(&sql, params![project.id], |r| r.get(0))
            .unwrap_or(0)
    };

    let mut last_roles: BTreeMap<String, String> = BTreeMap::new();
    {
        let sql = format!(
            "SELECT e.session_id, e.role
             FROM events e JOIN sessions s ON s.id = e.session_id
             WHERE {scope}
               AND e.seq = (SELECT MAX(e2.seq) FROM events e2 WHERE e2.session_id = e.session_id)"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![project.id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (session_id, role) = row?;
            last_roles.insert(session_id, role);
        }
    }

    let mut session_metrics: BTreeMap<String, (i64, i64)> = BTreeMap::new();
    if has_metrics {
        let sql = format!(
            "SELECT m.session_id, m.interruptions, m.continuation_requests
             FROM session_intervention_metrics m
             JOIN sessions s ON s.id = m.session_id
             WHERE {scope}"
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![project.id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (session_id, interruptions, continuations) = row?;
            session_metrics.insert(session_id, (interruptions, continuations));
        }
    }

    let mut read_aggs: BTreeMap<String, ReadAgg> = BTreeMap::new();
    let mut error_aggs: BTreeMap<String, ErrorAgg> = BTreeMap::new();
    let mut command_aggs: BTreeMap<String, CommandAgg> = BTreeMap::new();
    let mut corrections: Vec<CorrectionItem> = Vec::new();
    let mut interrupted_meta: BTreeSet<String> = BTreeSet::new();
    let mut files_read_total: i64 = 0;
    let mut human_corrections_total: i64 = 0;

    let meta_select = if has_metadata {
        "COALESCE(m.provenance, ''), COALESCE(m.interaction_intent, ''), COALESCE(m.is_duplicate, 0)"
    } else {
        "'' AS provenance, '' AS interaction_intent, 0 AS is_duplicate"
    };
    let meta_join = if has_metadata {
        "LEFT JOIN event_metadata m ON m.event_id = e.id"
    } else {
        ""
    };
    let sql = format!(
        "SELECT e.id, e.session_id, e.seq, e.timestamp, e.role, e.event_type, e.tool_name,
                COALESCE(substr(e.content, 1, 4000), ''), e.is_error,
                {meta_select}
         FROM events e
         JOIN sessions s ON s.id = e.session_id
         {meta_join}
         WHERE {scope}
           AND (e.event_type IN ('tool_use', 'tool_result')
                OR (e.role = 'user' AND e.event_type = 'message'))
         ORDER BY e.session_id ASC, e.seq ASC"
    );
    {
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(params![project.id])?;
        while let Some(row) = rows.next()? {
            let event_id: i64 = row.get(0)?;
            let session_id: String = row.get(1)?;
            let _seq: i64 = row.get(2)?;
            let timestamp: Option<String> = row.get(3)?;
            let role: String = row.get(4)?;
            let event_type: String = row.get(5)?;
            let tool_name: Option<String> = row.get(6)?;
            let content: String = row.get(7)?;
            let is_error: i64 = row.get(8)?;
            let provenance: String = row.get(9)?;
            let intent: String = row.get(10)?;
            let is_duplicate: i64 = row.get(11)?;

            if event_type == "tool_use" {
                let tool = tool_name.as_deref().unwrap_or("");
                if is_read_tool(tool) {
                    if let Some((display, key)) = extract_file_path(&content, &project.root_path) {
                        files_read_total += 1;
                        let agg = read_aggs.entry(key).or_insert_with(|| ReadAgg {
                            display,
                            ..Default::default()
                        });
                        agg.count += 1;
                        agg.sessions.insert(session_id.clone());
                        push_limited_event(&mut agg.event_ids, event_id, 12);
                        max_ts(&mut agg.last_observed, timestamp.as_deref());
                    }
                } else if is_shell_tool(tool) {
                    if let Some(cmd) = extract_command(&content) {
                        let normalized = normalize_command(&cmd);
                        if !normalized.is_empty() {
                            let key = normalized.to_ascii_lowercase();
                            let display = display_command(&cmd);
                            let agg = command_aggs.entry(key).or_insert_with(|| CommandAgg {
                                display,
                                ..Default::default()
                            });
                            agg.count += 1;
                            agg.sessions.insert(session_id.clone());
                            push_limited_event(&mut agg.event_ids, event_id, 12);
                            max_ts(&mut agg.last_observed, timestamp.as_deref());
                        }
                    }
                }
            } else if event_type == "tool_result" && is_error != 0 {
                let signature = classify_error_signature(&content);
                let agg = error_aggs
                    .entry(signature.to_string())
                    .or_insert_with(|| ErrorAgg {
                        sample: truncate_chars(&collapse_whitespace(&content), 240),
                        ..Default::default()
                    });
                agg.count += 1;
                agg.sessions.insert(session_id.clone());
                push_limited_event(&mut agg.event_ids, event_id, 12);
                if let Some(tool) = tool_name.as_deref().filter(|t| !t.trim().is_empty()) {
                    agg.tools.insert(tool.to_string());
                }
                max_ts(&mut agg.last_observed, timestamp.as_deref());
            } else if role == "user" && event_type == "message" {
                if provenance == "control_message" && intent == "interruption" {
                    interrupted_meta.insert(session_id.clone());
                }
                let is_correction_intent = matches!(
                    intent.as_str(),
                    "correction" | "retry_instruction" | "requirement_change" | "rejection"
                );
                if (provenance == "human" || provenance == "control_message")
                    && is_correction_intent
                    && is_duplicate == 0
                    && !content.trim().is_empty()
                {
                    human_corrections_total += 1;
                    if corrections.len() < 20 {
                        corrections.push(CorrectionItem {
                            session_id: session_id.clone(),
                            event_id,
                            intent: intent.clone(),
                            snippet: truncate_chars(&collapse_whitespace(&content), 180),
                        });
                    }
                }
            }
        }
    }

    let mut counts = EvidenceCounts {
        sessions_scoped: sessions.len() as i64,
        events_scanned,
        files_read_total,
        human_corrections: human_corrections_total,
        ..Default::default()
    };

    let mut items: Vec<EvidenceItem> = Vec::new();

    // 1. Repeatedly read files.
    {
        let mut groups: Vec<(String, ReadAgg)> = read_aggs
            .into_iter()
            .filter(|(_, g)| g.count >= 2)
            .collect();
        groups.sort_by(|a, b| {
            b.1.count
                .cmp(&a.1.count)
                .then_with(|| b.1.sessions.len().cmp(&a.1.sessions.len()))
                .then_with(|| a.0.cmp(&b.0))
        });
        counts.repeated_read_files = groups.len() as i64;
        counts.repeated_read_events = groups.iter().map(|(_, g)| g.count).sum();
        for (_, g) in groups.into_iter().take(12) {
            let sessions_n = g.sessions.len() as i64;
            items.push(EvidenceItem {
                evidence_id: String::new(),
                kind: "repeated_file_read".to_string(),
                summary: format!(
                    "{} was read {} times across {} session(s)",
                    g.display, g.count, sessions_n
                ),
                count: g.count,
                distinct_sessions: sessions_n,
                session_ids: g.sessions.into_iter().collect(),
                event_ids: g.event_ids,
                last_observed: g.last_observed,
            });
        }
    }

    // 2. Recurring tool errors.
    {
        let mut groups: Vec<(String, ErrorAgg)> = error_aggs.into_iter().collect();
        groups.sort_by(|a, b| {
            b.1.count
                .cmp(&a.1.count)
                .then_with(|| b.1.sessions.len().cmp(&a.1.sessions.len()))
                .then_with(|| a.0.cmp(&b.0))
        });
        counts.error_events_total = groups.iter().map(|(_, g)| g.count).sum();
        counts.recurring_error_patterns =
            groups.iter().filter(|(_, g)| g.count >= 2).count() as i64;
        counts.recurring_error_events = groups
            .iter()
            .filter(|(_, g)| g.count >= 2)
            .map(|(_, g)| g.count)
            .sum();
        for (signature, g) in groups.into_iter().take(12) {
            let sessions_n = g.sessions.len() as i64;
            let tools = if g.tools.is_empty() {
                "unknown tool".to_string()
            } else {
                g.tools.into_iter().collect::<Vec<_>>().join(", ")
            };
            let kind = if g.count >= 2 {
                "recurring_tool_error"
            } else {
                "tool_error"
            };
            items.push(EvidenceItem {
                evidence_id: String::new(),
                kind: kind.to_string(),
                summary: format!(
                    "{} occurred {} time(s) across {} session(s) in tool(s) {}; sample: {}",
                    signature, g.count, sessions_n, tools, g.sample
                ),
                count: g.count,
                distinct_sessions: sessions_n,
                session_ids: g.sessions.into_iter().collect(),
                event_ids: g.event_ids,
                last_observed: g.last_observed,
            });
        }
    }

    // 3. Repeated commands.
    {
        let mut groups: Vec<(String, CommandAgg)> = command_aggs
            .into_iter()
            .filter(|(_, g)| g.count >= 2)
            .collect();
        groups.sort_by(|a, b| {
            b.1.count
                .cmp(&a.1.count)
                .then_with(|| b.1.sessions.len().cmp(&a.1.sessions.len()))
                .then_with(|| a.0.cmp(&b.0))
        });
        counts.repeated_commands = groups.len() as i64;
        counts.repeated_command_events = groups.iter().map(|(_, g)| g.count).sum();
        for (_, g) in groups.into_iter().take(12) {
            let sessions_n = g.sessions.len() as i64;
            items.push(EvidenceItem {
                evidence_id: String::new(),
                kind: "repeated_command".to_string(),
                summary: format!(
                    "Command `{}` ran {} times across {} session(s)",
                    g.display, g.count, sessions_n
                ),
                count: g.count,
                distinct_sessions: sessions_n,
                session_ids: g.sessions.into_iter().collect(),
                event_ids: g.event_ids,
                last_observed: g.last_observed,
            });
        }
    }

    // 4. Filtered human corrections.
    for correction in corrections {
        items.push(EvidenceItem {
            evidence_id: String::new(),
            kind: "human_correction".to_string(),
            summary: format!(
                "Filtered human {} signal: {}",
                correction.intent, correction.snippet
            ),
            count: 1,
            distinct_sessions: 1,
            session_ids: vec![correction.session_id],
            event_ids: vec![correction.event_id],
            last_observed: None,
        });
    }

    // 5. Interrupted or unfinished sessions for handoff artifacts.
    {
        let mut interrupted: Vec<EvidenceItem> = Vec::new();
        for session in sessions.values() {
            let (interruptions, continuations) =
                session_metrics.get(&session.id).copied().unwrap_or((0, 0));
            let last_role = last_roles.get(&session.id).map(String::as_str);
            let is_interrupted = interrupted_meta.contains(&session.id)
                || interruptions > 0
                || continuations > 0
                || last_role == Some("user")
                || (session.error_signals > 0 && last_role != Some("assistant"));
            if !is_interrupted {
                continue;
            }
            let title = session
                .title
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(|t| truncate_chars(t, 80))
                .unwrap_or_else(|| "Untitled session".to_string());
            interrupted.push(EvidenceItem {
                evidence_id: String::new(),
                kind: "interrupted_session".to_string(),
                summary: format!(
                    "Unfinished or interrupted session \"{}\" (source: {}, last_role: {}, errors: {})",
                    title,
                    session.source_name,
                    last_role.unwrap_or("none"),
                    session.error_signals
                ),
                count: 1,
                distinct_sessions: 1,
                session_ids: vec![session.id.clone()],
                event_ids: Vec::new(),
                last_observed: session
                    .ended_at
                    .clone()
                    .or_else(|| session.started_at.clone()),
            });
        }
        interrupted.sort_by(|a, b| {
            b.last_observed
                .cmp(&a.last_observed)
                .then_with(|| a.summary.cmp(&b.summary))
        });
        counts.interrupted_sessions = interrupted.len() as i64;
        items.extend(interrupted.into_iter().take(20));
    }

    // 6. Project manifests.
    counts.manifests = project.manifests.len() as i64;
    for manifest in &project.manifests {
        items.push(EvidenceItem {
            evidence_id: String::new(),
            kind: "project_manifest".to_string(),
            summary: manifest_summary(project, manifest),
            count: 1,
            distinct_sessions: 0,
            session_ids: Vec::new(),
            event_ids: Vec::new(),
            last_observed: None,
        });
    }

    let mut bundle = EvidenceBundle { counts, items };
    bundle.assign_evidence_ids();
    Ok(bundle)
}

fn refs_for_kinds(bundle: &EvidenceBundle, kinds: &[&str]) -> Vec<String> {
    bundle
        .items
        .iter()
        .filter(|item| kinds.contains(&item.kind.as_str()))
        .map(|item| item.evidence_id.clone())
        .take(8)
        .collect()
}

fn build_recommendations(project: &ProjectInfo, bundle: &EvidenceBundle) -> Vec<Recommendation> {
    let counts = bundle.counts.clone();
    let mut recommendations = Vec::new();

    let repo_score = counts.repeated_read_events * 2
        + counts.repeated_read_files * 5
        + counts.sessions_scoped
        + counts.manifests * 2;
    let repo_needed = counts.repeated_read_files > 0
        || counts.files_read_total >= 3
        || (counts.manifests > 0 && counts.sessions_scoped > 0);
    if repo_needed && repo_score > 0 {
        recommendations.push(Recommendation {
            id: format!("repo_map:{}", project.id),
            rank: 0,
            artifact_type: ArtifactType::RepoMap.as_str().to_string(),
            title: "Generate REPO_MAP.md".to_string(),
            reason: format!(
                "{} repeated file(s) with {} repeated read event(s), {} read event(s) total, and {} project manifest(s) in {} scoped session(s).",
                counts.repeated_read_files,
                counts.repeated_read_events,
                counts.files_read_total,
                counts.manifests,
                counts.sessions_scoped
            ),
            priority: "medium".to_string(),
            score: repo_score,
            evidence_counts: counts.clone(),
            estimated_token_overhead: TokenBudget::Standard.max_tokens(),
            recommended_token_budget: TokenBudget::Standard.as_str().to_string(),
            target_path: ArtifactType::RepoMap.default_target_path().to_string(),
            evidence_refs: refs_for_kinds(
                bundle,
                &["repeated_file_read", "project_manifest", "repeated_command"],
            ),
        });
    }

    let agents_score = counts.human_corrections * 4
        + counts.recurring_error_events * 2
        + counts.repeated_read_files * 2
        + if !project.has_agents_md && counts.sessions_scoped > 0 {
            5
        } else {
            0
        };
    let agents_needed = counts.human_corrections > 0
        || counts.recurring_error_events > 0
        || counts.repeated_read_files > 0
        || (!project.has_agents_md && counts.sessions_scoped > 0);
    if agents_needed && agents_score > 0 {
        recommendations.push(Recommendation {
            id: format!("agents_md:{}", project.id),
            rank: 0,
            artifact_type: ArtifactType::AgentsMd.as_str().to_string(),
            title: if project.has_agents_md {
                "Improve AGENTS.md".to_string()
            } else {
                "Generate AGENTS.md".to_string()
            },
            reason: format!(
                "{} filtered human correction(s), {} recurring error event(s), {} repeated file(s), and has_agents_md={} across {} scoped session(s).",
                counts.human_corrections,
                counts.recurring_error_events,
                counts.repeated_read_files,
                project.has_agents_md,
                counts.sessions_scoped
            ),
            priority: "high".to_string(),
            score: agents_score,
            evidence_counts: counts.clone(),
            estimated_token_overhead: TokenBudget::Compact.max_tokens(),
            recommended_token_budget: TokenBudget::Compact.as_str().to_string(),
            target_path: ArtifactType::AgentsMd.default_target_path().to_string(),
            evidence_refs: refs_for_kinds(
                bundle,
                &[
                    "human_correction",
                    "recurring_tool_error",
                    "tool_error",
                    "repeated_file_read",
                    "repeated_command",
                ],
            ),
        });
    }

    let troubleshooting_score = counts.recurring_error_events * 3
        + counts.recurring_error_patterns * 4
        + counts.error_events_total;
    if counts.error_events_total > 0 && troubleshooting_score > 0 {
        recommendations.push(Recommendation {
            id: format!("troubleshooting_md:{}", project.id),
            rank: 0,
            artifact_type: ArtifactType::TroubleshootingMd.as_str().to_string(),
            title: "Create TROUBLESHOOTING.md".to_string(),
            reason: format!(
                "{} total tool error event(s), {} recurring pattern(s), and {} recurring error event(s) observed.",
                counts.error_events_total,
                counts.recurring_error_patterns,
                counts.recurring_error_events
            ),
            priority: "high".to_string(),
            score: troubleshooting_score,
            evidence_counts: counts.clone(),
            estimated_token_overhead: TokenBudget::Standard.max_tokens(),
            recommended_token_budget: TokenBudget::Standard.as_str().to_string(),
            target_path: ArtifactType::TroubleshootingMd
                .default_target_path()
                .to_string(),
            evidence_refs: refs_for_kinds(
                bundle,
                &[
                    "recurring_tool_error",
                    "tool_error",
                    "repeated_command",
                    "repeated_file_read",
                ],
            ),
        });
    }

    let handoff_score = counts.interrupted_sessions * 5 + counts.error_events_total;
    if counts.interrupted_sessions > 0 && handoff_score > 0 {
        recommendations.push(Recommendation {
            id: format!("handoff_md:{}", project.id),
            rank: 0,
            artifact_type: ArtifactType::HandoffMd.as_str().to_string(),
            title: "Generate HANDOFF.md for interrupted sessions".to_string(),
            reason: format!(
                "{} interrupted or unfinished session(s) and {} tool error event(s) are available for handoff.",
                counts.interrupted_sessions, counts.error_events_total
            ),
            priority: "medium".to_string(),
            score: handoff_score,
            evidence_counts: counts.clone(),
            estimated_token_overhead: TokenBudget::Compact.max_tokens(),
            recommended_token_budget: TokenBudget::Compact.as_str().to_string(),
            target_path: ArtifactType::HandoffMd.default_target_path().to_string(),
            evidence_refs: refs_for_kinds(
                bundle,
                &[
                    "interrupted_session",
                    "human_correction",
                    "recurring_tool_error",
                    "tool_error",
                ],
            ),
        });
    }

    recommendations.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.artifact_type.cmp(&b.artifact_type))
    });
    for (idx, rec) in recommendations.iter_mut().enumerate() {
        rec.rank = idx + 1;
    }
    recommendations
}

/// Analyze a project's history and return ranked, evidence-backed artifact
/// recommendations. Returned evidence is redacted locally before serialization.
pub fn analyze_project(conn: &Connection, project_id: i64) -> Result<ProjectOptimizationAnalysis> {
    let project = resolve_project(conn, project_id)?;
    let bundle = select_project_evidence(conn, &project)?;
    let recommendations = build_recommendations(&project, &bundle);
    let (redacted_evidence, redaction) = redact_evidence_bundle(&project, &bundle, false)?;
    let existing_artifacts = if crate::adapters::table_exists(conn, "generated_artifacts")? {
        conn.query_row(
            "SELECT COUNT(*) FROM generated_artifacts WHERE project_id = ?1",
            params![project.id],
            |r| r.get(0),
        )
        .unwrap_or(0)
    } else {
        0
    };
    Ok(ProjectOptimizationAnalysis {
        generated_at: now_rfc3339(),
        project,
        counts: bundle.counts,
        evidence: redacted_evidence,
        redaction,
        recommendations,
        existing_artifacts,
    })
}
