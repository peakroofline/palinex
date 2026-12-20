//! Deterministic evaluation harness for task-aware context retrieval.
//!
//! Used by the regression test suite and available to callers that want to
//! measure recall@5 / recall@10, irrelevant-inclusion rate, critical
//! constraint recall, context size and retrieval latency against a local
//! database. Also contains the loader for the synthetic multi-area fixture
//! (`tests/fixtures/context_retrieval/multi_area_project.json`).

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::time::Instant;

use super::assembler::{assemble_task_handoff, AssembledHandoff};
use super::query::{retrieve_context, ContextBudget, ContextItem, ContextQuery};

/// One independently specified retrieval evaluation query.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetrievalEvalQuery {
    pub name: String,
    #[serde(default)]
    pub task: Option<String>,
    #[serde(default)]
    pub relevant_paths: Vec<String>,
    /// Substrings expected among relevant items' paths/content (recall).
    #[serde(default)]
    pub expected_markers: Vec<String>,
    /// Substrings that must survive into the assembled markdown
    /// (critical constraint recall, e.g. `vcvars64.bat`).
    #[serde(default)]
    pub critical_constraints: Vec<String>,
    /// Substrings that must never appear (cross-project leakage).
    #[serde(default)]
    pub forbidden_markers: Vec<String>,
    #[serde(default)]
    pub budget: ContextBudget,
    #[serde(default)]
    pub include_stale: bool,
}

/// Measured result for one evaluation query.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetrievalEvalResult {
    pub name: String,
    pub recall_at_5: f64,
    pub recall_at_10: f64,
    pub irrelevant_inclusion_rate: f64,
    pub critical_constraint_recall: f64,
    pub estimated_tokens: usize,
    pub budget_target_tokens: usize,
    pub latency_ms: u128,
    pub forbidden_marker_hits: usize,
    pub fallback_used: bool,
    pub selected_count: usize,
}

fn lower(s: &str) -> String {
    s.to_ascii_lowercase()
}

fn item_haystack(item: &ContextItem) -> String {
    format!("{} {} {}", item.paths.join(" "), item.content, item.title).to_ascii_lowercase()
}

fn marker_in_items(marker: &str, items: &[ContextItem]) -> bool {
    let needle = lower(marker);
    items.iter().any(|it| item_haystack(it).contains(&needle))
}

fn recall_at(markers: &[String], items: &[ContextItem], k: usize) -> f64 {
    if markers.is_empty() {
        return 1.0;
    }
    let top: Vec<ContextItem> = items.iter().take(k).cloned().collect();
    let hits = markers.iter().filter(|m| marker_in_items(m, &top)).count();
    hits as f64 / markers.len() as f64
}

fn irrelevant_rate(markers: &[String], items: &[ContextItem]) -> f64 {
    let top: Vec<&ContextItem> = items.iter().take(10).collect();
    if top.is_empty() {
        return 0.0;
    }
    let mut irrelevant = 0usize;
    for item in &top {
        let hay = item_haystack(item);
        let matches_expected = markers.iter().any(|m| hay.contains(&lower(m)));
        let exempt = matches!(
            item.kind.as_str(),
            "constraint" | "environment_prerequisite" | "instruction_file"
        );
        if !matches_expected && !exempt {
            irrelevant += 1;
        }
    }
    irrelevant as f64 / top.len() as f64
}

/// Evaluate a set of queries against one project in a local database.
/// Deterministic apart from wall-clock latency and the `retrieved_at`
/// timestamps inside the assembled handoff.
pub fn evaluate_retrieval(
    conn: &Connection,
    project_id: i64,
    queries: &[RetrievalEvalQuery],
) -> Result<Vec<RetrievalEvalResult>> {
    let mut out = Vec::new();
    for q in queries {
        let query = ContextQuery {
            project_id,
            task: q.task.clone(),
            source_session_id: None,
            relevant_paths: q.relevant_paths.clone(),
            branch: None,
            budget: q.budget,
            include_stale: q.include_stale,
            project_root: None,
        };
        let started = Instant::now();
        let ctx = retrieve_context(conn, &query)?;
        let handoff: AssembledHandoff = assemble_task_handoff(conn, &query)?;
        let latency_ms = started.elapsed().as_millis();

        // Critical constraints are measured in the final handoff below,
        // where they must always appear. Ranking is scored on task evidence.
        let markers = q.expected_markers.clone();
        let recall5 = recall_at(&markers, &ctx.items, 5);
        let recall10 = recall_at(&markers, &ctx.items, 10);
        let irrelevant = irrelevant_rate(&markers, &ctx.items);
        let critical_recall = if q.critical_constraints.is_empty() {
            1.0
        } else {
            let md = lower(&handoff.markdown);
            let hits = q
                .critical_constraints
                .iter()
                .filter(|c| md.contains(&lower(c)))
                .count();
            hits as f64 / q.critical_constraints.len() as f64
        };
        let md = lower(&handoff.markdown);
        let forbidden_hits = q
            .forbidden_markers
            .iter()
            .filter(|m| md.contains(&lower(m)))
            .count();
        out.push(RetrievalEvalResult {
            name: q.name.clone(),
            recall_at_5: recall5,
            recall_at_10: recall10,
            irrelevant_inclusion_rate: irrelevant,
            critical_constraint_recall: critical_recall,
            estimated_tokens: handoff.stats.estimated_tokens,
            budget_target_tokens: handoff.budget_target_tokens,
            latency_ms,
            forbidden_marker_hits: forbidden_hits,
            fallback_used: handoff.fallback_used,
            selected_count: handoff.stats.selected_count,
        });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Synthetic fixture loader
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct FxProject {
    id: i64,
    name: String,
    root_path: String,
    #[serde(default)]
    primary_language: Option<String>,
    #[serde(default)]
    has_agents_md: bool,
    #[serde(default)]
    has_claude_md: bool,
}

#[derive(Debug, Deserialize)]
struct FxSession {
    id: String,
    source_name: String,
    #[serde(default)]
    project_id: Option<i64>,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    started_at: Option<String>,
    #[serde(default)]
    ended_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FxEvent {
    session_id: String,
    seq: i64,
    #[serde(default)]
    timestamp: Option<String>,
    role: String,
    event_type: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    tool_name: Option<String>,
    #[serde(default)]
    is_error: bool,
}

#[derive(Debug, Deserialize)]
struct FxTask {
    project_id: i64,
    title: String,
    #[serde(default)]
    objective: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    outcome_classification: Option<String>,
    #[serde(default)]
    requirements: Vec<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    updated_at: Option<String>,
}

#[derive(Debug, Deserialize)]
struct FxEventMeta {
    session_id: String,
    seq: i64,
    provenance: String,
    #[serde(default)]
    is_duplicate: bool,
}

#[derive(Debug, Deserialize)]
struct FixtureData {
    #[serde(default)]
    projects: Vec<FxProject>,
    #[serde(default)]
    sessions: Vec<FxSession>,
    #[serde(default)]
    events: Vec<FxEvent>,
    #[serde(default)]
    tasks: Vec<FxTask>,
    #[serde(default)]
    event_metadata: Vec<FxEventMeta>,
}

/// Summary counts after loading a fixture.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FixtureSummary {
    pub projects: usize,
    pub sessions: usize,
    pub events: usize,
    pub tasks: usize,
    pub event_metadata: usize,
}

/// Load a synthetic retrieval fixture (JSON) into an existing database.
/// Returns counts of inserted rows. Fails if a referenced session or project
/// is missing.
pub fn load_retrieval_fixture(conn: &Connection, fixture_json: &str) -> Result<FixtureSummary> {
    let data: FixtureData =
        serde_json::from_str(fixture_json).context("parse retrieval fixture JSON")?;
    let mut summary = FixtureSummary::default();
    let now = "2026-12-18T00:00:00Z";

    for p in &data.projects {
        conn.execute(
            "INSERT INTO projects (
                id, name, root_path, primary_language, has_agents_md, has_claude_md,
                created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
            params![
                p.id,
                p.name,
                p.root_path,
                p.primary_language,
                if p.has_agents_md { 1 } else { 0 },
                if p.has_claude_md { 1 } else { 0 },
                now
            ],
        )
        .with_context(|| format!("insert fixture project {}", p.id))?;
        summary.projects += 1;
    }

    for s in &data.sessions {
        conn.execute(
            "INSERT INTO sessions (
                id, source_name, project_id, title, started_at, ended_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                s.id,
                s.source_name,
                s.project_id,
                s.title,
                s.started_at,
                s.ended_at
            ],
        )
        .with_context(|| format!("insert fixture session {}", s.id))?;
        summary.sessions += 1;
    }

    for ev in &data.events {
        conn.execute(
            "INSERT INTO events (
                session_id, seq, timestamp, role, event_type, content, tool_name, is_error
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                ev.session_id,
                ev.seq,
                ev.timestamp,
                ev.role,
                ev.event_type,
                ev.content,
                ev.tool_name,
                if ev.is_error { 1 } else { 0 }
            ],
        )
        .with_context(|| {
            format!(
                "insert fixture event session={} seq={}",
                ev.session_id, ev.seq
            )
        })?;
        summary.events += 1;
    }

    for t in &data.tasks {
        let requirements =
            serde_json::to_string(&t.requirements).unwrap_or_else(|_| "[]".to_string());
        conn.execute(
            "INSERT INTO tasks (
                project_id, title, objective, status, outcome_classification,
                requirements_json, session_id, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            params![
                t.project_id,
                t.title,
                t.objective.clone().unwrap_or_default(),
                t.status
                    .clone()
                    .unwrap_or_else(|| "inconclusive".to_string()),
                t.outcome_classification
                    .clone()
                    .unwrap_or_else(|| "inconclusive".to_string()),
                requirements,
                t.session_id,
                t.updated_at.clone().unwrap_or_else(|| now.to_string())
            ],
        )
        .with_context(|| format!("insert fixture task {}", t.title))?;
        summary.tasks += 1;
    }

    for m in &data.event_metadata {
        let event_id: Option<i64> = conn
            .query_row(
                "SELECT id FROM events WHERE session_id = ?1 AND seq = ?2",
                params![m.session_id, m.seq],
                |r| r.get(0),
            )
            .optional()?;
        let Some(event_id) = event_id else {
            continue;
        };
        conn.execute(
            "INSERT INTO event_metadata (
                event_id, session_id, provenance, provenance_reason, content_hash,
                is_duplicate, duplicate_of_seq, duplicate_kind, interaction_intent,
                intent_confidence, intent_classification, intent_version, error_source,
                classification_version, updated_at
             ) VALUES (?1, ?2, ?3, NULL, NULL, ?4, NULL, NULL, 'not_applicable',
                       0.0, 'observed', '1', NULL, '1', ?5)
             ON CONFLICT(event_id) DO UPDATE SET
                provenance = excluded.provenance,
                is_duplicate = excluded.is_duplicate",
            params![
                event_id,
                m.session_id,
                m.provenance,
                if m.is_duplicate { 1 } else { 0 },
                now
            ],
        )
        .with_context(|| format!("insert fixture event_metadata event {event_id}"))?;
        summary.event_metadata += 1;
    }

    Ok(summary)
}
