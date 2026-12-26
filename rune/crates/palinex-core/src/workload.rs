//! Deterministic task-intelligence and personal workload fingerprinting.
//!
//! The deterministic path runs locally at zero model cost. It decomposes
//! sessions into task episodes, classifies episodes into the six P0
//! capabilities, and builds four targeted benchmark suite profiles. The
//! optional semantic refinement path redacts a bounded number of ambiguous or
//! high-leverage episode openings, asks a structured backend to classify only
//! capability and explicit constraints with evidence refs, and caches results
//! in `analysis_cache`.
//!
//! Outcomes are never inferred here. Unknown or inconclusive outcomes remain
//! unknown.

use anyhow::{anyhow, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use crate::inference::{CancellationToken, ChatMessage, CompletionRequest, SemanticBackend};
use crate::redaction::{RedactionPolicy, Redactor, REDACTION_VERSION};
use crate::tasks::{
    classify_error_content, classify_session_events, extract_file_components, extract_tasks,
    is_test_command, load_session_events, sha256_hex, ClassifiedEvent, HumanIntervention,
    LoadedEvent, TaskExtractionOptions, TaskRecord,
};

pub const CAPABILITY_DATA_TRANSFORMATION: &str = "data_transformation";
pub const CAPABILITY_BUSINESS_LOGIC: &str = "business_logic";
pub const CAPABILITY_DEBUGGING_REPAIR: &str = "debugging_repair";
pub const CAPABILITY_CONSTRAINT_ADHERENCE: &str = "constraint_adherence";
pub const CAPABILITY_REPO_NAVIGATION: &str = "repo_navigation";
pub const CAPABILITY_CONTEXT_UTILIZATION: &str = "context_utilization";

/// The six P0 capability keys in stable output order.
pub const P0_CAPABILITIES: [&str; 6] = [
    CAPABILITY_DATA_TRANSFORMATION,
    CAPABILITY_BUSINESS_LOGIC,
    CAPABILITY_DEBUGGING_REPAIR,
    CAPABILITY_CONSTRAINT_ADHERENCE,
    CAPABILITY_REPO_NAVIGATION,
    CAPABILITY_CONTEXT_UTILIZATION,
];

pub const WORKLOAD_METHOD_DETERMINISTIC: &str = "deterministic";
pub const WORKLOAD_METHOD_SEMANTIC_REFINED: &str = "semantic_refined";

pub const WORKLOAD_REFINE_PROMPT_VERSION: &str = "workload_refine_v1";
pub const WORKLOAD_REFINE_SCHEMA_VERSION: &str = "1";
pub const WORKLOAD_REFINE_SCHEMA_NAME: &str = "palinex_workload_episode";

const MAX_REFINE_EPISODES: usize = 25;
const MAX_ACTIVE_GAP_SECS: i64 = 120;
const MAX_OPENING_EVENTS: usize = 8;
const MAX_OPENING_EVENT_CHARS: usize = 700;
const MAX_SAMPLE_SESSION_IDS: usize = 5;
const MAX_EVIDENCE_REFS: usize = 32;
const MAX_COVERAGE_SESSION_IDS: usize = 50;

fn capability_label(capability: &str) -> &'static str {
    match capability {
        CAPABILITY_DATA_TRANSFORMATION => "Data transformation",
        CAPABILITY_BUSINESS_LOGIC => "Business logic",
        CAPABILITY_DEBUGGING_REPAIR => "Debugging and repair",
        CAPABILITY_CONSTRAINT_ADHERENCE => "Constraint adherence",
        CAPABILITY_REPO_NAVIGATION => "Repository navigation",
        CAPABILITY_CONTEXT_UTILIZATION => "Context utilization",
        _ => "Unknown capability",
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CapabilitySummary {
    pub capability: String,
    pub label: String,
    pub episode_count: usize,
    pub frequency_share: f64,
    pub active_time_secs: f64,
    pub cost_usd: f64,
    pub cost_share: f64,
    pub friction_rate: f64,
    pub sample_session_ids: Vec<String>,
    pub evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SuiteRecommendation {
    pub suite_type: String,
    pub label: String,
    pub description: String,
    pub capability_weights: BTreeMap<String, f64>,
    pub recommended_task_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct WorkloadCoverage {
    pub total_sessions: usize,
    pub sessions_with_metadata: usize,
    pub sessions_missing_metadata: usize,
    pub classified_sessions: usize,
    pub unclassified_sessions: usize,
    pub episodes_analyzed: usize,
    pub classified_episodes: usize,
    pub unclassified_episodes: usize,
    pub episode_coverage_ratio: f64,
    pub session_coverage_ratio: f64,
    pub unclassified_session_ids: Vec<String>,
    pub missing_metadata_session_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WorkloadFingerprint {
    pub generated_at: String,
    pub from: Option<String>,
    pub to: Option<String>,
    pub method: String,
    pub sessions_analyzed: usize,
    pub episodes_analyzed: usize,
    pub coverage: WorkloadCoverage,
    pub capabilities: Vec<CapabilitySummary>,
    pub suites: Vec<SuiteRecommendation>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct WorkloadConstraintClaim {
    pub text: String,
    pub evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SemanticEpisodeClassification {
    pub capability: String,
    pub constraints: Vec<WorkloadConstraintClaim>,
    pub evidence_refs: Vec<String>,
    pub confidence: f64,
    pub rationale: String,
}

/// Strict JSON schema for workload capability refinement.
pub fn workload_output_schema() -> serde_json::Value {
    let mut capabilities: Vec<&str> = P0_CAPABILITIES.to_vec();
    capabilities.push("unknown");
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["capability", "constraints", "evidence_refs", "confidence", "rationale"],
        "properties": {
            "capability": {"type": "string", "enum": capabilities},
            "constraints": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["text", "evidence_refs"],
                    "properties": {
                        "text": {"type": "string", "minLength": 1},
                        "evidence_refs": {
                            "type": "array",
                            "items": {"type": "string", "pattern": "^E[0-9]+$"},
                            "minItems": 1
                        }
                    }
                }
            },
            "evidence_refs": {
                "type": "array",
                "items": {"type": "string", "pattern": "^E[0-9]+$"}
            },
            "confidence": {"type": "number", "minimum": 0.0, "maximum": 1.0},
            "rationale": {"type": "string", "minLength": 1}
        }
    })
}

// ---------------------------------------------------------------------------
// Internal episode model
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct SessionRow {
    id: String,
    source_name: String,
    title: Option<String>,
    started_at: Option<String>,
    estimated_cost_usd: f64,
}

#[derive(Debug, Clone)]
struct PersistedTaskRow {
    task_key: String,
    event_start_seq: i64,
    event_end_seq: i64,
    objective: String,
    requirements_json: String,
    components_json: String,
    human_interventions_json: String,
    outcome_classification: String,
    provenance_json: String,
}

#[derive(Debug, Clone)]
struct WorkloadEpisode {
    task_key: String,
    session_id: String,
    objective: String,
    requirements: Vec<String>,
    components: Vec<String>,
    human_interventions: Vec<HumanIntervention>,
    corrections: Vec<HumanIntervention>,
    event_start_seq: i64,
    event_count: i64,
    estimated_cost_usd: f64,
    outcome_classification: String,
    events: Vec<LoadedEvent>,
    extra_evidence_event_ids: Vec<i64>,
    evidence_refs: Vec<String>,
    capability: Option<String>,
    classification_score: f64,
    classification_margin: f64,
    ambiguous: bool,
    active_time_secs: f64,
    friction_signals: usize,
    has_friction: bool,
}

#[derive(Debug, Clone)]
struct WorkloadMeta {
    generated_at: String,
    from: Option<String>,
    to: Option<String>,
    session_ids: Vec<String>,
    sessions_with_metadata: usize,
    sessions_missing_metadata: usize,
    missing_metadata_session_ids: Vec<String>,
    notes: Vec<String>,
}

#[derive(Debug, Clone)]
struct WorkloadBuild {
    meta: WorkloadMeta,
    episodes: Vec<WorkloadEpisode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkloadCacheEntry {
    cache_key: String,
    episode_key: String,
    evidence_hash: String,
    prompt_version: String,
    schema_version: String,
    model: String,
    redaction_version: String,
    classification: SemanticEpisodeClassification,
    cached_at: String,
}

#[derive(Debug, Clone, Default)]
struct ToolProfile {
    total_tool_uses: usize,
    read_like: usize,
    search_like: usize,
    edit_like: usize,
    test_runs: usize,
    distinct_read_files: usize,
    repeated_read_cues: usize,
}

struct CapabilityDecision {
    capability: Option<&'static str>,
    score: f64,
    margin: f64,
    ambiguous: bool,
}

#[derive(Default)]
struct CapabilityAgg {
    episode_count: usize,
    active_time_secs: f64,
    cost_usd: f64,
    friction_episodes: usize,
    sample_session_ids: Vec<String>,
    evidence_refs: Vec<String>,
}

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Compute the deterministic, zero-cost workload fingerprint for sessions in
/// `[from, to]` (inclusive date strings `YYYY-MM-DD`). No model calls are made.
pub fn compute_workload_fingerprint(
    conn: &Connection,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<WorkloadFingerprint> {
    let build = build_workload(conn, from, to, false)?;
    Ok(aggregate_fingerprint(
        &build.meta,
        &build.episodes,
        WORKLOAD_METHOD_DETERMINISTIC,
    ))
}

/// Refine ambiguous or high-leverage episodes with a structured semantic
/// backend. Up to 25 redacted episode openings are classified and cached in
/// `analysis_cache`. The returned fingerprint has `method =
/// "semantic_refined"`.
pub async fn refine_workload_fingerprint(
    db: Arc<Mutex<Connection>>,
    backend: &dyn SemanticBackend,
    model: &str,
    from: Option<&str>,
    to: Option<&str>,
    cancel: &CancellationToken,
) -> Result<WorkloadFingerprint> {
    if cancel.is_cancelled() {
        return Err(anyhow!("workload refinement cancelled"));
    }

    let (mut build, candidates) = {
        let conn = db
            .lock()
            .map_err(|_| anyhow!("workload database lock poisoned"))?;
        let build = build_workload(&conn, from, to, true)?;
        let candidates = select_refinement_candidates(&build.episodes);
        (build, candidates)
    };

    let candidate_count = candidates.len();
    let mut refined_count = 0usize;
    let mut cache_hits = 0usize;
    let mut failures = 0usize;
    let mut constraints_total = 0usize;

    for episode_idx in candidates {
        if cancel.is_cancelled() {
            return Err(anyhow!("workload refinement cancelled"));
        }

        let (messages, allowed_ids, evidence_hash) = {
            let episode = &build.episodes[episode_idx];
            build_workload_request(episode)
        };
        let cache_key = workload_cache_key(&evidence_hash, model);

        let cached = {
            let conn = db
                .lock()
                .map_err(|_| anyhow!("workload database lock poisoned"))?;
            read_workload_cache(&conn, &cache_key)?
        };

        let classification = if let Some(entry) = cached {
            cache_hits += 1;
            entry.classification
        } else {
            let request = CompletionRequest {
                model: model.to_string(),
                messages,
                schema_name: WORKLOAD_REFINE_SCHEMA_NAME.to_string(),
                schema: workload_output_schema(),
                max_tokens: 700,
                temperature: 0.0,
                task_key: build.episodes[episode_idx].task_key.clone(),
                allowed_event_ids: allowed_ids.clone(),
            };
            let response = match backend.complete(request, cancel).await {
                Ok(response) => response,
                Err(err) => {
                    if cancel.is_cancelled() {
                        return Err(anyhow!("workload refinement cancelled"));
                    }
                    failures += 1;
                    build.meta.notes.push(format!(
                        "Semantic refinement failed for episode {}: {}",
                        build.episodes[episode_idx].task_key,
                        sanitize_error(&err.to_string())
                    ));
                    continue;
                }
            };
            let classification =
                match parse_and_validate_workload_classification(&response.content, &allowed_ids) {
                    Ok(classification) => classification,
                    Err(err) => {
                        failures += 1;
                        build.meta.notes.push(format!(
                            "Semantic refinement output rejected for episode {}: {}",
                            build.episodes[episode_idx].task_key,
                            sanitize_error(&err.to_string())
                        ));
                        continue;
                    }
                };
            let entry = WorkloadCacheEntry {
                cache_key: cache_key.clone(),
                episode_key: build.episodes[episode_idx].task_key.clone(),
                evidence_hash: evidence_hash.clone(),
                prompt_version: WORKLOAD_REFINE_PROMPT_VERSION.to_string(),
                schema_version: WORKLOAD_REFINE_SCHEMA_VERSION.to_string(),
                model: if response.model.trim().is_empty() {
                    model.to_string()
                } else {
                    response.model.clone()
                },
                redaction_version: REDACTION_VERSION.to_string(),
                classification: classification.clone(),
                cached_at: Utc::now().to_rfc3339(),
            };
            {
                let conn = db
                    .lock()
                    .map_err(|_| anyhow!("workload database lock poisoned"))?;
                write_workload_cache(&conn, &entry)?;
            }
            classification
        };

        let mut refs_to_add = classification.evidence_refs.clone();
        for constraint in &classification.constraints {
            constraints_total += 1;
            refs_to_add.extend(constraint.evidence_refs.iter().cloned());
        }
        let episode = &mut build.episodes[episode_idx];
        for reference in refs_to_add {
            if !episode.evidence_refs.contains(&reference) {
                episode.evidence_refs.push(reference);
            }
        }
        sort_evidence_refs(&mut episode.evidence_refs);
        episode.evidence_refs.truncate(MAX_EVIDENCE_REFS);

        if classification.capability != "unknown"
            && P0_CAPABILITIES.contains(&classification.capability.as_str())
        {
            episode.capability = Some(classification.capability.clone());
            episode.ambiguous = false;
            refined_count += 1;
        }
    }

    if candidate_count == 0 {
        build.meta.notes.push(
            "No ambiguous or high-leverage episodes required semantic refinement.".to_string(),
        );
    } else {
        build.meta.notes.push(format!(
            "Semantic refinement evaluated {} candidate episode(s): {} refined, {} cache hit(s), {} failure(s), {} constraint(s) extracted.",
            candidate_count, refined_count, cache_hits, failures, constraints_total
        ));
    }

    Ok(aggregate_fingerprint(
        &build.meta,
        &build.episodes,
        WORKLOAD_METHOD_SEMANTIC_REFINED,
    ))
}

// ---------------------------------------------------------------------------
// Deterministic build
// ---------------------------------------------------------------------------

/// Only the refinement needs the events of an episode after this. They hold
/// the text of the whole history, so other callers do not keep them.
fn build_workload(
    conn: &Connection,
    from: Option<&str>,
    to: Option<&str>,
    keep_events: bool,
) -> Result<WorkloadBuild> {
    let generated_at = Utc::now().to_rfc3339();
    let mut notes = Vec::new();

    if !table_exists(conn, "sessions")? {
        notes.push("Sessions table is unavailable; no workload data was analyzed.".to_string());
        return Ok(WorkloadBuild {
            meta: WorkloadMeta {
                generated_at,
                from: from.map(str::to_string),
                to: to.map(str::to_string),
                session_ids: Vec::new(),
                sessions_with_metadata: 0,
                sessions_missing_metadata: 0,
                missing_metadata_session_ids: Vec::new(),
                notes,
            },
            episodes: Vec::new(),
        });
    }

    let sessions = load_workload_sessions(conn, from, to)?;
    let session_ids: Vec<String> = sessions.iter().map(|s| s.id.clone()).collect();

    // Load persisted task rows for each session. Sessions without persisted
    // tasks fall back to deterministic extraction over their events.
    let mut persisted_by_session: HashMap<String, Vec<PersistedTaskRow>> = HashMap::new();
    let mut need_extract_ids: Vec<String> = Vec::new();
    let tasks_table = table_exists(conn, "tasks")?;
    for session in &sessions {
        let rows = if tasks_table {
            match load_persisted_task_rows(conn, &session.id) {
                Ok(rows) => rows,
                Err(err) => {
                    notes.push(format!(
                        "Failed to load persisted tasks for session {}: {}",
                        session.id,
                        sanitize_error(&err.to_string())
                    ));
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        if rows.is_empty() {
            need_extract_ids.push(session.id.clone());
        } else {
            persisted_by_session.insert(session.id.clone(), rows);
        }
    }

    let mut extracted_by_session: HashMap<String, Vec<TaskRecord>> = HashMap::new();
    if !need_extract_ids.is_empty() {
        let opts = TaskExtractionOptions {
            session_ids: Some(need_extract_ids),
            ..Default::default()
        };
        match extract_tasks(conn, &opts) {
            Ok(tasks) => {
                for task in tasks {
                    extracted_by_session
                        .entry(task.session_id.clone())
                        .or_default()
                        .push(task);
                }
            }
            Err(err) => {
                notes.push(format!(
                    "Deterministic task extraction fell back to session-level episodes: {}",
                    sanitize_error(&err.to_string())
                ));
            }
        }
    }

    let mut episodes: Vec<WorkloadEpisode> = Vec::new();
    let mut sessions_with_metadata = 0usize;
    let mut sessions_missing_metadata = 0usize;
    let mut missing_metadata_session_ids: Vec<String> = Vec::new();

    for session in &sessions {
        let session_events = match load_session_events(conn, &session.id) {
            Ok(events) => events,
            Err(err) => {
                notes.push(format!(
                    "Failed to load events for session {}: {}",
                    session.id,
                    sanitize_error(&err.to_string())
                ));
                Vec::new()
            }
        };
        let classified = classify_session_events(&session.source_name, &session_events);

        let metadata_missing = session
            .started_at
            .as_deref()
            .unwrap_or("")
            .trim()
            .is_empty()
            || session.source_name.trim().is_empty()
            || session_events.is_empty();
        if metadata_missing {
            sessions_missing_metadata += 1;
            if missing_metadata_session_ids.len() < MAX_COVERAGE_SESSION_IDS {
                missing_metadata_session_ids.push(session.id.clone());
            }
        } else {
            sessions_with_metadata += 1;
        }

        let mut session_episodes: Vec<WorkloadEpisode> = Vec::new();
        if let Some(rows) = persisted_by_session.remove(&session.id) {
            for row in rows {
                let episode = episode_from_persisted(row, session, &session_events);
                session_episodes.push(finalize_episode(episode, &classified));
            }
        } else if let Some(tasks) = extracted_by_session.remove(&session.id) {
            for task in tasks {
                let episode = episode_from_task(task, session, &session_events);
                session_episodes.push(finalize_episode(episode, &classified));
            }
        }

        if session_episodes.is_empty() && !session_events.is_empty() {
            let episode = fallback_episode(session, &session_events, &classified);
            session_episodes.push(finalize_episode(episode, &classified));
        }

        session_episodes.sort_by(|a, b| {
            a.event_start_seq
                .cmp(&b.event_start_seq)
                .then_with(|| a.task_key.cmp(&b.task_key))
        });
        if !keep_events {
            for episode in &mut session_episodes {
                episode.events = Vec::new();
            }
        }
        episodes.extend(session_episodes);
    }

    Ok(WorkloadBuild {
        meta: WorkloadMeta {
            generated_at,
            from: from.map(str::to_string),
            to: to.map(str::to_string),
            session_ids,
            sessions_with_metadata,
            sessions_missing_metadata,
            missing_metadata_session_ids,
            notes,
        },
        episodes,
    })
}

fn load_workload_sessions(
    conn: &Connection,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<Vec<SessionRow>> {
    let mut sql = String::from(
        "SELECT s.id, s.source_name, s.title, s.started_at, COALESCE(s.estimated_cost_usd, 0.0)
         FROM sessions s WHERE 1=1",
    );
    let mut args: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(from) = from {
        sql.push_str(&format!(
            " AND substr(COALESCE(s.started_at,''),1,10) >= ?{}",
            args.len() + 1
        ));
        args.push(rusqlite::types::Value::Text(from.to_string()));
    }
    if let Some(to) = to {
        sql.push_str(&format!(
            " AND substr(COALESCE(s.started_at,''),1,10) <= ?{}",
            args.len() + 1
        ));
        args.push(rusqlite::types::Value::Text(to.to_string()));
    }
    sql.push_str(" ORDER BY COALESCE(s.started_at,'') ASC, s.id ASC");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), |r| {
        Ok(SessionRow {
            id: r.get(0)?,
            source_name: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
            title: r.get(2)?,
            started_at: r.get(3)?,
            estimated_cost_usd: r.get::<_, Option<f64>>(4)?.unwrap_or(0.0),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn load_persisted_task_rows(conn: &Connection, session_id: &str) -> Result<Vec<PersistedTaskRow>> {
    let mut stmt = conn.prepare(
        "SELECT task_key, COALESCE(event_start_seq,0), COALESCE(event_end_seq,0),
                COALESCE(objective,''), COALESCE(requirements_json,'[]'),
                COALESCE(components_json,'[]'), COALESCE(human_interventions_json,'[]'),
                COALESCE(outcome_classification,'inconclusive'), COALESCE(provenance_json,'{}')
         FROM tasks
         WHERE task_key IS NOT NULL AND session_id = ?1
         ORDER BY COALESCE(event_start_seq,0) ASC, task_key ASC",
    )?;
    let rows = stmt.query_map(params![session_id], |r| {
        Ok(PersistedTaskRow {
            task_key: r.get(0)?,
            event_start_seq: r.get(1)?,
            event_end_seq: r.get(2)?,
            objective: r.get(3)?,
            requirements_json: r.get(4)?,
            components_json: r.get(5)?,
            human_interventions_json: r.get(6)?,
            outcome_classification: r.get(7)?,
            provenance_json: r.get(8)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn episode_from_persisted(
    row: PersistedTaskRow,
    session: &SessionRow,
    session_events: &[LoadedEvent],
) -> WorkloadEpisode {
    let requirements: Vec<String> =
        serde_json::from_str(&row.requirements_json).unwrap_or_default();
    let components: Vec<String> = serde_json::from_str(&row.components_json).unwrap_or_default();
    let human_interventions: Vec<HumanIntervention> =
        serde_json::from_str(&row.human_interventions_json).unwrap_or_default();
    let provenance: serde_json::Value =
        serde_json::from_str(&row.provenance_json).unwrap_or(serde_json::Value::Null);
    let events = slice_events(session_events, row.event_start_seq, row.event_end_seq);
    let provenance_cost = provenance
        .get("estimated_cost_usd")
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0);
    let estimated_cost_usd = if provenance_cost > 0.0 {
        provenance_cost
    } else {
        proportional_cost(session, session_events, &events)
    };
    let provenance_event_count = provenance
        .get("event_count")
        .and_then(|v| v.as_i64())
        .unwrap_or(0);
    let event_count = if provenance_event_count > 0 {
        provenance_event_count
    } else {
        events.len() as i64
    };
    let objective = if row.objective.trim().is_empty() {
        session.title.clone().unwrap_or_default()
    } else {
        row.objective
    };
    WorkloadEpisode {
        task_key: row.task_key,
        session_id: session.id.clone(),
        objective,
        requirements,
        components,
        human_interventions,
        corrections: Vec::new(),
        event_start_seq: row.event_start_seq,
        event_count,
        estimated_cost_usd,
        outcome_classification: row.outcome_classification,
        events,
        extra_evidence_event_ids: Vec::new(),
        evidence_refs: Vec::new(),
        capability: None,
        classification_score: 0.0,
        classification_margin: 0.0,
        ambiguous: true,
        active_time_secs: 0.0,
        friction_signals: 0,
        has_friction: false,
    }
}

fn episode_from_task(
    task: TaskRecord,
    session: &SessionRow,
    session_events: &[LoadedEvent],
) -> WorkloadEpisode {
    let events = slice_events(session_events, task.event_start_seq, task.event_end_seq);
    let estimated_cost_usd = if task.estimated_cost_usd > 0.0 {
        task.estimated_cost_usd
    } else {
        proportional_cost(session, session_events, &events)
    };
    let event_count = if task.event_count > 0 {
        task.event_count
    } else {
        events.len() as i64
    };
    let objective = if task.objective.trim().is_empty() {
        session.title.clone().unwrap_or_default()
    } else {
        task.objective
    };
    WorkloadEpisode {
        task_key: task.task_key,
        session_id: session.id.clone(),
        objective,
        requirements: task.requirements,
        components: task.components,
        human_interventions: task.human_interventions,
        corrections: Vec::new(),
        event_start_seq: task.event_start_seq,
        event_count,
        estimated_cost_usd,
        outcome_classification: task.outcome_classification,
        events,
        extra_evidence_event_ids: task.evidence_refs.iter().map(|r| r.event_id).collect(),
        evidence_refs: Vec::new(),
        capability: None,
        classification_score: 0.0,
        classification_margin: 0.0,
        ambiguous: true,
        active_time_secs: 0.0,
        friction_signals: 0,
        has_friction: false,
    }
}

fn fallback_episode(
    session: &SessionRow,
    session_events: &[LoadedEvent],
    classified: &[ClassifiedEvent],
) -> WorkloadEpisode {
    let mut events = session_events.to_vec();
    events.sort_by_key(|e| e.seq);
    let event_start_seq = events.first().map(|e| e.seq).unwrap_or(1);
    let objective = session
        .title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .or_else(|| {
            classified
                .iter()
                .find(|e| {
                    e.provenance == "human" && !e.is_duplicate && !e.content.trim().is_empty()
                })
                .map(|e| e.content.trim().chars().take(600).collect())
        })
        .unwrap_or_default();
    let mut components = Vec::new();
    for event in &events {
        if event.event_type == "tool_use" {
            components.extend(extract_file_components(
                event.tool_name.as_deref(),
                &event.content,
            ));
        }
    }
    components.sort();
    components.dedup();
    let human_interventions = interventions_from_classified(classified);
    WorkloadEpisode {
        task_key: format!("session:{}", session.id),
        session_id: session.id.clone(),
        objective,
        requirements: Vec::new(),
        components,
        human_interventions,
        corrections: Vec::new(),
        event_start_seq,
        event_count: events.len() as i64,
        estimated_cost_usd: session.estimated_cost_usd.max(0.0),
        outcome_classification: "inconclusive".to_string(),
        events,
        extra_evidence_event_ids: Vec::new(),
        evidence_refs: Vec::new(),
        capability: None,
        classification_score: 0.0,
        classification_margin: 0.0,
        ambiguous: true,
        active_time_secs: 0.0,
        friction_signals: 0,
        has_friction: false,
    }
}

fn interventions_from_classified(classified: &[ClassifiedEvent]) -> Vec<HumanIntervention> {
    classified
        .iter()
        .filter(|c| {
            (c.provenance == "human" || c.provenance == "control_message")
                && !c.is_duplicate
                && !c.content.trim().is_empty()
                && matches!(
                    c.interaction_intent.as_str(),
                    "retry_instruction"
                        | "correction"
                        | "rejection"
                        | "requirement_change"
                        | "interruption"
                        | "continuation_request"
                        | "human_control"
                )
        })
        .map(|c| HumanIntervention {
            event_id: c.event_id,
            seq: c.seq,
            intervention_type: c.interaction_intent.clone(),
            confidence: c.intent_confidence,
            classification: c.intent_classification.clone(),
            text: c.content.trim().chars().take(600).collect(),
        })
        .collect()
}

fn proportional_cost(
    session: &SessionRow,
    session_events: &[LoadedEvent],
    episode_events: &[LoadedEvent],
) -> f64 {
    if session.estimated_cost_usd <= 0.0 || session_events.is_empty() || episode_events.is_empty() {
        return 0.0;
    }
    session.estimated_cost_usd * (episode_events.len() as f64 / session_events.len() as f64)
}

fn slice_events(events: &[LoadedEvent], start: i64, end: i64) -> Vec<LoadedEvent> {
    let mut out: Vec<LoadedEvent> = if start <= 0 || end < start {
        events.to_vec()
    } else {
        events
            .iter()
            .filter(|e| e.seq >= start && e.seq <= end)
            .cloned()
            .collect()
    };
    out.sort_by_key(|e| e.seq);
    out
}

fn finalize_episode(
    mut episode: WorkloadEpisode,
    classified: &[ClassifiedEvent],
) -> WorkloadEpisode {
    let event_ids: HashSet<i64> = episode.events.iter().map(|e| e.event_id).collect();
    let mut corrections: Vec<HumanIntervention> = classified
        .iter()
        .filter(|c| {
            event_ids.contains(&c.event_id)
                && c.provenance == "human"
                && !c.is_duplicate
                && is_correction_intent(&c.interaction_intent)
        })
        .map(|c| HumanIntervention {
            event_id: c.event_id,
            seq: c.seq,
            intervention_type: c.interaction_intent.clone(),
            confidence: c.intent_confidence,
            classification: c.intent_classification.clone(),
            text: c.content.trim().chars().take(600).collect(),
        })
        .collect();
    if corrections.is_empty() && episode.events.is_empty() {
        corrections = episode
            .human_interventions
            .iter()
            .filter(|h| is_correction_intent(&h.intervention_type))
            .cloned()
            .collect();
    }
    episode.corrections = corrections;
    episode.active_time_secs = compute_active_time(&episode.events);

    let mut error_categories: HashMap<&'static str, usize> = HashMap::new();
    for event in &episode.events {
        if event.is_error {
            let category = classify_error_content(event.tool_name.as_deref(), &event.content);
            *error_categories.entry(category).or_insert(0) += 1;
        }
    }
    let recurring_errors: usize = error_categories.values().filter(|count| **count >= 2).sum();
    episode.friction_signals = episode.corrections.len() + recurring_errors;
    episode.has_friction = episode.friction_signals > 0;
    episode.evidence_refs =
        collect_evidence_refs(&episode.events, &episode.extra_evidence_event_ids);

    let decision = classify_episode(&episode);
    episode.capability = decision.capability.map(str::to_string);
    episode.classification_score = decision.score;
    episode.classification_margin = decision.margin;
    episode.ambiguous = decision.ambiguous;
    episode
}

fn is_correction_intent(intent: &str) -> bool {
    matches!(
        intent,
        "correction" | "retry_instruction" | "rejection" | "requirement_change"
    )
}

fn compute_active_time(events: &[LoadedEvent]) -> f64 {
    let mut timestamps: Vec<i64> = events
        .iter()
        .filter_map(|e| e.timestamp.as_deref().and_then(parse_ts_seconds))
        .collect();
    timestamps.sort_unstable();
    timestamps.dedup();
    if timestamps.len() < 2 {
        return 0.0;
    }
    let mut total = 0i64;
    for pair in timestamps.windows(2) {
        let gap = (pair[1] - pair[0]).max(0);
        total += gap.min(MAX_ACTIVE_GAP_SECS);
    }
    total as f64
}

fn parse_ts_seconds(ts: &str) -> Option<i64> {
    let trimmed = ts.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.timestamp());
    }
    if let Ok(v) = trimmed.parse::<f64>() {
        return Some(v as i64);
    }
    None
}

fn collect_evidence_refs(events: &[LoadedEvent], extra_ids: &[i64]) -> Vec<String> {
    let mut ids: Vec<i64> = extra_ids.to_vec();
    if let Some(first) = events.first() {
        ids.push(first.event_id);
    }
    if let Some(last) = events.last() {
        ids.push(last.event_id);
    }
    for event in events.iter().take(4) {
        ids.push(event.event_id);
    }
    for event in events {
        if event.event_type == "tool_use" || event.is_error {
            ids.push(event.event_id);
        }
    }
    ids.retain(|id| *id > 0);
    ids.sort_unstable();
    ids.dedup();
    ids.truncate(MAX_EVIDENCE_REFS);
    ids.into_iter().map(|id| format!("E{id}")).collect()
}

fn sort_evidence_refs(refs: &mut [String]) {
    refs.sort_by_key(|r| (evidence_ref_number(r), r.clone()));
}

fn evidence_ref_number(reference: &str) -> i64 {
    reference
        .strip_prefix('E')
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(i64::MAX)
}

// ---------------------------------------------------------------------------
// Deterministic capability classification
// ---------------------------------------------------------------------------

fn tool_profile(events: &[LoadedEvent]) -> ToolProfile {
    let mut profile = ToolProfile::default();
    let mut file_reads: HashMap<String, usize> = HashMap::new();

    for event in events {
        if event.event_type != "tool_use" {
            continue;
        }
        profile.total_tool_uses += 1;
        let name = event
            .tool_name
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();
        if is_test_command(event.tool_name.as_deref(), &event.content) {
            profile.test_runs += 1;
        }
        let read_like = name.contains("read")
            || name.contains("view")
            || name.contains("open")
            || name.contains("cat")
            || name.contains("head")
            || name.contains("tail")
            || name.contains("show")
            || name.contains("get_file");
        let search_like = name.contains("grep")
            || name.contains("search")
            || name.contains("glob")
            || name.contains("find")
            || name.contains("list")
            || name == "ls"
            || name.contains("ripgrep")
            || name.contains("codebase");
        let edit_like = name.contains("edit")
            || name.contains("write")
            || name.contains("patch")
            || name.contains("replace")
            || name.contains("apply")
            || name.contains("create")
            || name.contains("delete")
            || name.contains("remove")
            || name.contains("rename")
            || name.contains("move");

        if read_like {
            profile.read_like += 1;
        }
        if search_like {
            profile.search_like += 1;
        }
        if edit_like {
            profile.edit_like += 1;
        }
        if read_like || search_like {
            for component in extract_file_components(event.tool_name.as_deref(), &event.content) {
                *file_reads
                    .entry(component.to_ascii_lowercase())
                    .or_insert(0) += 1;
            }
        }
    }

    profile.distinct_read_files = file_reads.len();
    let repeated_files = file_reads.values().filter(|count| **count >= 2).count();
    let read_total = profile.read_like + profile.search_like;
    if repeated_files > 0
        || (read_total >= 3
            && profile.distinct_read_files > 0
            && read_total > profile.distinct_read_files)
    {
        profile.repeated_read_cues = 1;
    }
    profile
}

fn keyword_hits(text: &str, needles: &[&str]) -> usize {
    needles
        .iter()
        .filter(|needle| text.contains(**needle))
        .count()
}

fn classify_episode(episode: &WorkloadEpisode) -> CapabilityDecision {
    let mut objective_text = episode.objective.to_ascii_lowercase();
    for requirement in &episode.requirements {
        objective_text.push(' ');
        objective_text.push_str(&requirement.to_ascii_lowercase());
    }
    let profile = tool_profile(&episode.events);

    let mut constraint_text = objective_text.clone();
    let mut context_text = objective_text.clone();
    for intervention in episode
        .human_interventions
        .iter()
        .chain(episode.corrections.iter())
    {
        let lower = intervention.text.to_ascii_lowercase();
        constraint_text.push(' ');
        constraint_text.push_str(&lower);
        context_text.push(' ');
        context_text.push_str(&lower);
    }

    let data_cues = [
        "parse",
        "transform",
        "convert",
        "csv",
        "json",
        "yaml",
        "xml",
        "etl",
        "aggregate",
        "normalize",
        "dedup",
        "pivot",
        "dataframe",
        "pandas",
        "numpy",
        "sql",
        "extract data",
        "data pipeline",
        "export",
        "import data",
        "reshape",
        "merge data",
        "clean data",
        "report",
        "chart",
        "plot",
        "dataset",
    ];
    let mut data_score = 2.0 * keyword_hits(&objective_text, &data_cues) as f64;
    let data_extension = episode.components.iter().any(|component| {
        let lower = component.to_ascii_lowercase();
        [
            ".csv", ".json", ".yaml", ".yml", ".xml", ".parquet", ".xlsx", ".sql",
        ]
        .iter()
        .any(|ext| lower.ends_with(ext))
    });
    if data_extension {
        data_score += 1.5;
    }

    let business_cues = [
        "implement",
        "feature",
        "endpoint",
        "api",
        "route",
        "handler",
        "service",
        "component",
        "page",
        "form",
        "workflow",
        "business rule",
        "validation",
        "calculate",
        "billing",
        "order",
        "invoice",
        "checkout",
        "dashboard",
        "auth",
        "login",
        "signup",
        "state management",
        "domain",
        "add a",
        "add an",
        "add new",
        "build a",
        "build an",
        "create a",
        "create an",
    ];
    let mut business_score = 1.5 * keyword_hits(&objective_text, &business_cues) as f64;
    if profile.edit_like > 0 {
        business_score += 1.0;
    }
    if profile.edit_like >= 3 {
        business_score += 0.5;
    }

    let debug_cues = [
        "fix",
        "debug",
        "bug",
        "crash",
        "broken",
        "not working",
        "doesn't work",
        "doesnt work",
        "failing",
        "failed",
        "failure",
        "regression",
        "traceback",
        "exception",
        "repair",
        "resolve",
        "error when",
        "issue with",
        "wrong output",
        "unexpected",
    ];
    let mut debug_score = 2.5 * keyword_hits(&objective_text, &debug_cues) as f64;
    if !episode.corrections.is_empty() {
        debug_score += (episode.corrections.len().min(2) as f64) * 0.75;
    }
    if profile.test_runs > 0 && profile.edit_like > 0 {
        debug_score += 1.0;
    }

    let constraint_needles = [
        "must",
        "only",
        "do not",
        "don't",
        "dont",
        "without",
        "preserve",
        "keep ",
        "ensure",
        "require",
        "exact",
        "strict",
        "no changes",
        "backwards",
        "compat",
        "format",
        "lint",
        "style",
        "avoid",
        "never",
        "always",
        "limit",
        "instead of",
        "not allowed",
        "constraint",
        "invariant",
        "public api",
    ];
    let constraint_cues = keyword_hits(&constraint_text, &constraint_needles);
    let mut constraint_score = (1.5 * constraint_cues as f64).min(6.0);
    if constraint_cues > 0
        && ["refactor", "rename", "migrate", "cleanup", "clean up"]
            .iter()
            .any(|word| objective_text.contains(word))
    {
        constraint_score += 1.5;
    }

    let repo_cues = [
        "explain",
        "where is",
        "find ",
        "locate",
        "understand",
        "investigate",
        "review",
        "audit",
        "how does",
        "trace",
        "navigate",
        "map the",
        "inspect",
        "summarize",
        "architecture",
        "codebase",
    ];
    let mut repo_score = 2.0 * keyword_hits(&objective_text, &repo_cues) as f64;
    let read_total = profile.read_like + profile.search_like;
    let total_tools = profile.total_tool_uses.max(1) as f64;
    if read_total >= 2 && (read_total as f64 / total_tools) >= 0.6 {
        repo_score += 2.0;
    }
    if profile.repeated_read_cues > 0 {
        repo_score += 1.5;
    }
    if profile.distinct_read_files >= 5 {
        repo_score += 1.0;
    }
    if profile.edit_like == 0 && read_total >= 3 {
        repo_score += 1.0;
    }

    let context_cues = [
        "continue",
        "previous",
        "earlier",
        "as discussed",
        "based on the context",
        "based on existing",
        "from before",
        "same as",
        "existing",
        "above",
        "prior",
        "resume",
        "pick up where",
        "remember",
        "context",
    ];
    let mut context_score = 1.5 * keyword_hits(&context_text, &context_cues) as f64;
    let continuation_count = episode
        .human_interventions
        .iter()
        .filter(|h| h.intervention_type == "continuation_request")
        .count();
    if continuation_count >= 1 {
        context_score += 1.5;
    }
    let human_messages = episode
        .events
        .iter()
        .filter(|e| e.role == "user" && e.event_type == "message" && !e.content.trim().is_empty())
        .count();
    if human_messages >= 3 {
        context_score += 1.0;
    }
    let cache_read_tokens: i64 = episode.events.iter().map(|e| e.cache_read_tokens).sum();
    let input_tokens: i64 = episode.events.iter().map(|e| e.input_tokens).sum();
    if cache_read_tokens >= 20_000
        || (cache_read_tokens > 0 && input_tokens > 0 && cache_read_tokens > input_tokens * 2)
    {
        context_score += 1.5;
    }
    if episode.event_count >= 40 || episode.events.len() >= 40 {
        context_score += 1.0;
    }
    if episode.components.len() >= 8 {
        context_score += 0.5;
    }

    let scored: [(&'static str, f64); 6] = [
        (CAPABILITY_DEBUGGING_REPAIR, debug_score),
        (CAPABILITY_CONSTRAINT_ADHERENCE, constraint_score),
        (CAPABILITY_DATA_TRANSFORMATION, data_score),
        (CAPABILITY_REPO_NAVIGATION, repo_score),
        (CAPABILITY_CONTEXT_UTILIZATION, context_score),
        (CAPABILITY_BUSINESS_LOGIC, business_score),
    ];

    let mut best_key: Option<&'static str> = None;
    let mut best_score = 0.0f64;
    let mut second_score = 0.0f64;
    for (key, score) in scored {
        if score > best_score {
            second_score = best_score;
            best_score = score;
            best_key = Some(key);
        } else if score > second_score {
            second_score = score;
        }
    }

    if best_score < 1.0 {
        return CapabilityDecision {
            capability: None,
            score: best_score,
            margin: (best_score - second_score).max(0.0),
            ambiguous: true,
        };
    }

    let margin = (best_score - second_score).max(0.0);
    CapabilityDecision {
        capability: best_key,
        score: best_score,
        margin,
        ambiguous: best_score < 2.0 || margin < 1.0,
    }
}

// ---------------------------------------------------------------------------
// Aggregation
// ---------------------------------------------------------------------------

fn aggregate_fingerprint(
    meta: &WorkloadMeta,
    episodes: &[WorkloadEpisode],
    method: &str,
) -> WorkloadFingerprint {
    let total_episodes = episodes.len();
    let total_cost: f64 = episodes.iter().map(|e| e.estimated_cost_usd.max(0.0)).sum();

    let mut aggs: HashMap<String, CapabilityAgg> = P0_CAPABILITIES
        .iter()
        .map(|cap| ((*cap).to_string(), CapabilityAgg::default()))
        .collect();

    let mut classified_episodes = 0usize;
    let mut classified_session_ids: HashSet<&str> = HashSet::new();
    for episode in episodes {
        let Some(capability) = episode.capability.as_deref() else {
            continue;
        };
        let Some(agg) = aggs.get_mut(capability) else {
            continue;
        };
        classified_episodes += 1;
        classified_session_ids.insert(episode.session_id.as_str());
        agg.episode_count += 1;
        agg.active_time_secs += episode.active_time_secs.max(0.0);
        agg.cost_usd += episode.estimated_cost_usd.max(0.0);
        if episode.has_friction {
            agg.friction_episodes += 1;
        }
        if agg.sample_session_ids.len() < MAX_SAMPLE_SESSION_IDS
            && !agg.sample_session_ids.contains(&episode.session_id)
        {
            agg.sample_session_ids.push(episode.session_id.clone());
        }
        for reference in &episode.evidence_refs {
            if !agg.evidence_refs.contains(reference) {
                agg.evidence_refs.push(reference.clone());
            }
        }
    }

    let mut capabilities = Vec::with_capacity(P0_CAPABILITIES.len());
    for cap in P0_CAPABILITIES {
        let agg = aggs.remove(cap).unwrap_or_default();
        let episode_count = agg.episode_count;
        let frequency_share = if total_episodes > 0 {
            episode_count as f64 / total_episodes as f64
        } else {
            0.0
        };
        let cost_usd = agg.cost_usd.max(0.0);
        let cost_share = if total_cost > 0.0 {
            cost_usd / total_cost
        } else {
            0.0
        };
        let friction_rate = if episode_count > 0 {
            agg.friction_episodes as f64 / episode_count as f64
        } else {
            0.0
        };
        let mut evidence_refs = agg.evidence_refs;
        sort_evidence_refs(&mut evidence_refs);
        evidence_refs.dedup();
        evidence_refs.truncate(MAX_EVIDENCE_REFS);
        capabilities.push(CapabilitySummary {
            capability: cap.to_string(),
            label: capability_label(cap).to_string(),
            episode_count,
            frequency_share,
            active_time_secs: agg.active_time_secs,
            cost_usd,
            cost_share,
            friction_rate,
            sample_session_ids: agg.sample_session_ids,
            evidence_refs,
        });
    }

    let total_sessions = meta.session_ids.len();
    let classified_sessions = meta
        .session_ids
        .iter()
        .filter(|id| classified_session_ids.contains(id.as_str()))
        .count();
    let unclassified_sessions = total_sessions.saturating_sub(classified_sessions);
    let unclassified_session_ids: Vec<String> = meta
        .session_ids
        .iter()
        .filter(|id| !classified_session_ids.contains(id.as_str()))
        .take(MAX_COVERAGE_SESSION_IDS)
        .cloned()
        .collect();
    let unclassified_episodes = total_episodes.saturating_sub(classified_episodes);
    let coverage = WorkloadCoverage {
        total_sessions,
        sessions_with_metadata: meta.sessions_with_metadata,
        sessions_missing_metadata: meta.sessions_missing_metadata,
        classified_sessions,
        unclassified_sessions,
        episodes_analyzed: total_episodes,
        classified_episodes,
        unclassified_episodes,
        episode_coverage_ratio: if total_episodes > 0 {
            classified_episodes as f64 / total_episodes as f64
        } else {
            0.0
        },
        session_coverage_ratio: if total_sessions > 0 {
            classified_sessions as f64 / total_sessions as f64
        } else {
            0.0
        },
        unclassified_session_ids,
        missing_metadata_session_ids: meta.missing_metadata_session_ids.clone(),
    };

    let mut notes = meta.notes.clone();
    if total_sessions == 0 {
        notes.push("No sessions matched the requested range.".to_string());
    }
    if coverage.sessions_missing_metadata > 0 {
        notes.push(format!(
            "{} session(s) had missing metadata or no events and are tracked in coverage.",
            coverage.sessions_missing_metadata
        ));
    }
    if coverage.unclassified_episodes > 0 {
        notes.push(format!(
            "{} episode(s) remained unclassified; they are excluded from capability shares but reduce coverage.",
            coverage.unclassified_episodes
        ));
    }
    let unknown_outcomes = episodes
        .iter()
        .filter(|episode| {
            let outcome = episode.outcome_classification.trim().to_ascii_lowercase();
            outcome.is_empty() || outcome == "inconclusive" || outcome == "unknown"
        })
        .count();
    if unknown_outcomes > 0 {
        notes.push(format!(
            "{} episode(s) have unknown or inconclusive outcomes; outcomes are never inferred.",
            unknown_outcomes
        ));
    }
    notes.push(
        "Frequency and cost shares use all analyzed episodes as the denominator; unclassified episodes reduce classified shares."
            .to_string(),
    );

    let suites = build_suites(&capabilities, episodes, &mut notes);

    WorkloadFingerprint {
        generated_at: meta.generated_at.clone(),
        from: meta.from.clone(),
        to: meta.to.clone(),
        method: method.to_string(),
        sessions_analyzed: total_sessions,
        episodes_analyzed: total_episodes,
        coverage,
        capabilities,
        suites,
        notes,
    }
}

fn build_suites(
    capabilities: &[CapabilitySummary],
    episodes: &[WorkloadEpisode],
    notes: &mut Vec<String>,
) -> Vec<SuiteRecommendation> {
    let total_episodes = episodes.len();

    let mut daily_raw = BTreeMap::new();
    let mut pain_raw = BTreeMap::new();
    let mut expensive_raw = BTreeMap::new();
    let mut context_raw = BTreeMap::new();
    for cap in capabilities {
        daily_raw.insert(cap.capability.clone(), cap.frequency_share.max(0.0));
        pain_raw.insert(
            cap.capability.clone(),
            cap.friction_rate.max(0.0) * cap.episode_count as f64,
        );
        expensive_raw.insert(cap.capability.clone(), cap.cost_share.max(0.0));
        let base = match cap.capability.as_str() {
            CAPABILITY_REPO_NAVIGATION => 0.40,
            CAPABILITY_CONTEXT_UTILIZATION => 0.35,
            CAPABILITY_CONSTRAINT_ADHERENCE => 0.25,
            _ => 0.0,
        };
        let frequency = cap.frequency_share.max(0.0);
        let context_weight = if base > 0.0 {
            base + frequency
        } else {
            frequency * 0.5
        };
        context_raw.insert(cap.capability.clone(), context_weight);
    }

    let daily_weights = normalize_or_uniform(&daily_raw, "daily_driver", notes);
    let pain_weights = normalize_or_uniform(&pain_raw, "pain_points", notes);
    let expensive_weights = normalize_or_uniform(&expensive_raw, "expensive_work", notes);
    let context_weights = normalize_or_uniform(&context_raw, "context_efficiency", notes);

    let friction_episodes: usize = capabilities
        .iter()
        .map(|cap| (cap.friction_rate * cap.episode_count as f64).round() as usize)
        .sum();
    let cost_episodes = episodes
        .iter()
        .filter(|episode| episode.estimated_cost_usd > 0.0)
        .count();
    let context_episodes = episodes
        .iter()
        .filter(|episode| {
            matches!(
                episode.capability.as_deref(),
                Some(CAPABILITY_REPO_NAVIGATION)
                    | Some(CAPABILITY_CONTEXT_UTILIZATION)
                    | Some(CAPABILITY_CONSTRAINT_ADHERENCE)
            )
        })
        .count();
    let recommended = |preferred: usize| -> usize {
        if total_episodes == 0 {
            0
        } else {
            preferred.max(1).min(total_episodes).min(10)
        }
    };

    vec![
        SuiteRecommendation {
            suite_type: "daily_driver".to_string(),
            label: "Daily driver".to_string(),
            description:
                "Task mix weighted by how often each capability appears in your episodes."
                    .to_string(),
            capability_weights: daily_weights,
            recommended_task_count: recommended(total_episodes),
        },
        SuiteRecommendation {
            suite_type: "pain_points".to_string(),
            label: "Pain points".to_string(),
            description:
                "Task mix weighted by friction: provenance-filtered corrections and recurring errors per episode."
                    .to_string(),
            capability_weights: pain_weights,
            recommended_task_count: recommended(friction_episodes),
        },
        SuiteRecommendation {
            suite_type: "expensive_work".to_string(),
            label: "Expensive work".to_string(),
            description: "Task mix weighted by estimated cost share.".to_string(),
            capability_weights: expensive_weights,
            recommended_task_count: recommended(cost_episodes),
        },
        SuiteRecommendation {
            suite_type: "context_efficiency".to_string(),
            label: "Context efficiency".to_string(),
            description:
                "Task mix weighted toward repository navigation, context utilization, and constraint adherence."
                    .to_string(),
            capability_weights: context_weights,
            recommended_task_count: recommended(context_episodes),
        },
    ]
}

fn normalize_or_uniform(
    raw: &BTreeMap<String, f64>,
    suite_type: &str,
    notes: &mut Vec<String>,
) -> BTreeMap<String, f64> {
    let total: f64 = raw.values().map(|value| value.max(0.0)).sum();
    if total > 1e-12 {
        raw.iter()
            .map(|(key, value)| (key.clone(), value.max(0.0) / total))
            .collect()
    } else {
        notes.push(format!(
            "Suite '{suite_type}' had no non-zero signal; uniform capability weights were used."
        ));
        let count = raw.len().max(1) as f64;
        raw.keys().map(|key| (key.clone(), 1.0 / count)).collect()
    }
}

// ---------------------------------------------------------------------------
// Semantic refinement helpers
// ---------------------------------------------------------------------------

fn select_refinement_candidates(episodes: &[WorkloadEpisode]) -> Vec<usize> {
    let mut indices: Vec<usize> = episodes
        .iter()
        .enumerate()
        .filter(|(_, episode)| !episode.events.is_empty())
        .map(|(idx, _)| idx)
        .collect();
    indices.sort_by(|&a, &b| {
        let left = &episodes[a];
        let right = &episodes[b];
        let left_group = if left.ambiguous { 0u8 } else { 1u8 };
        let right_group = if right.ambiguous { 0u8 } else { 1u8 };
        left_group
            .cmp(&right_group)
            .then_with(|| {
                episode_leverage(right)
                    .partial_cmp(&episode_leverage(left))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| left.task_key.cmp(&right.task_key))
    });
    indices.truncate(MAX_REFINE_EPISODES);
    indices
}

fn episode_leverage(episode: &WorkloadEpisode) -> f64 {
    episode.estimated_cost_usd.max(0.0) * 10.0
        + episode.active_time_secs.max(0.0) / 60.0
        + episode.friction_signals as f64 * 2.0
        + episode.event_count.max(episode.events.len() as i64) as f64 * 0.05
        + if episode.capability.is_none() {
            5.0
        } else {
            0.0
        }
        + (2.0 - episode.classification_score.min(2.0)).max(0.0) * 0.25
}

const WORKLOAD_SYSTEM_PROMPT: &str = "You classify one programming task episode into exactly one P0 capability key: data_transformation, business_logic, debugging_repair, constraint_adherence, repo_navigation, or context_utilization. Use \"unknown\" when the provided opening does not support a capability. Extract only constraints explicitly stated in the opening, each with supporting evidence refs. Cite only refs of the form E<number> that appear in the provided events. Return JSON only matching the schema. Never infer outcomes, success, failure, or verification status.";

fn build_workload_request(episode: &WorkloadEpisode) -> (Vec<ChatMessage>, Vec<i64>, String) {
    let mut redactor = Redactor::new(RedactionPolicy::default());
    let mut event_items = Vec::new();
    let mut allowed_ids = Vec::new();
    for event in episode.events.iter().take(MAX_OPENING_EVENTS) {
        allowed_ids.push(event.event_id);
        event_items.push(serde_json::json!({
            "ref": format!("E{}", event.event_id),
            "role": event.role,
            "event_type": event.event_type,
            "tool_name": event.tool_name,
            "is_error": event.is_error,
            "content": truncate_chars(&event.content, MAX_OPENING_EVENT_CHARS),
        }));
    }
    let requirements: Vec<String> = episode
        .requirements
        .iter()
        .take(8)
        .map(|req| truncate_chars(req, 500))
        .collect();
    let mut payload = serde_json::json!({
        "episode_key": episode.task_key,
        "objective": truncate_chars(&episode.objective, 1_200),
        "requirements": requirements,
        "current_capability": episode.capability.clone().unwrap_or_else(|| "unknown".to_string()),
        "events": event_items,
    });
    redactor.redact_json(&mut payload);
    let user_content = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| "{}".to_string());
    let evidence_hash = sha256_hex(&user_content);
    let messages = vec![
        ChatMessage {
            role: "system".to_string(),
            content: WORKLOAD_SYSTEM_PROMPT.to_string(),
        },
        ChatMessage {
            role: "user".to_string(),
            content: user_content.clone(),
        },
    ];
    (messages, allowed_ids, evidence_hash)
}

fn workload_cache_key(evidence_hash: &str, model: &str) -> String {
    sha256_hex(&format!(
        "workload_refine|evidence_hash={evidence_hash}|prompt_version={WORKLOAD_REFINE_PROMPT_VERSION}|schema_version={WORKLOAD_REFINE_SCHEMA_VERSION}|model={model}|redaction_version={REDACTION_VERSION}"
    ))
}

fn read_workload_cache(conn: &Connection, cache_key: &str) -> Result<Option<WorkloadCacheEntry>> {
    if !table_exists(conn, "analysis_cache")? {
        return Ok(None);
    }
    let raw: Option<String> = conn
        .query_row(
            "SELECT result_json FROM analysis_cache WHERE content_hash = ?1",
            params![cache_key],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    let entry: Option<WorkloadCacheEntry> = serde_json::from_str(&raw).ok();
    Ok(entry.filter(|entry| entry.cache_key == cache_key))
}

fn write_workload_cache(conn: &Connection, entry: &WorkloadCacheEntry) -> Result<()> {
    if !table_exists(conn, "analysis_cache")? {
        return Ok(());
    }
    let result_json = serde_json::to_string(entry)?;
    conn.execute(
        "INSERT INTO analysis_cache (content_hash, prompt_version, model, result_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(content_hash) DO UPDATE SET
            prompt_version = excluded.prompt_version,
            model = excluded.model,
            result_json = excluded.result_json,
            created_at = excluded.created_at",
        params![
            entry.cache_key,
            entry.prompt_version,
            entry.model,
            result_json,
            entry.cached_at
        ],
    )?;
    Ok(())
}

fn parse_and_validate_workload_classification(
    content: &str,
    allowed_event_ids: &[i64],
) -> Result<SemanticEpisodeClassification> {
    let trimmed = content.trim();
    let json_text = if trimmed.starts_with("```") {
        let without_start = trimmed
            .strip_prefix("```json")
            .or_else(|| trimmed.strip_prefix("```"))
            .unwrap_or(trimmed);
        without_start
            .strip_suffix("```")
            .unwrap_or(without_start)
            .trim()
    } else {
        trimmed
    };
    let value: serde_json::Value =
        serde_json::from_str(json_text).map_err(|_| anyhow!("model response is not valid JSON"))?;
    let classification: SemanticEpisodeClassification = serde_json::from_value(value)
        .map_err(|e| anyhow!("model response does not match schema: {e}"))?;

    if classification.capability != "unknown"
        && !P0_CAPABILITIES.contains(&classification.capability.as_str())
    {
        return Err(anyhow!(
            "capability '{}' is not one of the allowed capability keys",
            classification.capability
        ));
    }
    if !(0.0..=1.0).contains(&classification.confidence) || classification.confidence.is_nan() {
        return Err(anyhow!("confidence must be between 0.0 and 1.0"));
    }
    if classification.rationale.trim().is_empty() {
        return Err(anyhow!("rationale must not be empty"));
    }
    if classification.capability != "unknown" && classification.evidence_refs.is_empty() {
        return Err(anyhow!(
            "evidence_refs must cite at least one input event for a known capability"
        ));
    }
    let allowed: HashSet<i64> = allowed_event_ids.iter().copied().collect();
    for reference in &classification.evidence_refs {
        validate_evidence_ref(reference, &allowed)?;
    }
    for constraint in &classification.constraints {
        if constraint.text.trim().is_empty() {
            return Err(anyhow!("constraint text must not be empty"));
        }
        if constraint.evidence_refs.is_empty() {
            return Err(anyhow!("constraint evidence_refs must not be empty"));
        }
        for reference in &constraint.evidence_refs {
            validate_evidence_ref(reference, &allowed)?;
        }
    }
    Ok(classification)
}

fn validate_evidence_ref(reference: &str, allowed: &HashSet<i64>) -> Result<()> {
    let number = reference
        .strip_prefix('E')
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or_else(|| anyhow!("invalid evidence ref '{reference}': expected E<number>"))?;
    if !allowed.contains(&number) {
        return Err(anyhow!(
            "invalid evidence ref '{reference}': event is not present in input evidence"
        ));
    }
    Ok(())
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        text.to_string()
    } else {
        text.chars().take(max_chars).collect()
    }
}

fn sanitize_error(message: &str) -> String {
    message.chars().take(240).collect()
}

fn table_exists(conn: &Connection, table: &str) -> Result<bool> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        params![table],
        |r| r.get(0),
    )?;
    Ok(count > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inference::{BoxFuture, CompletionResponse, TokenUsage};
    use rusqlite::params;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn test_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "
            CREATE TABLE projects (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                name TEXT NOT NULL,
                root_path TEXT NOT NULL UNIQUE,
                git_remote TEXT,
                primary_language TEXT,
                manifests_json TEXT,
                has_agents_md INTEGER NOT NULL DEFAULT 0,
                has_claude_md INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE TABLE sessions (
                id TEXT PRIMARY KEY,
                source_name TEXT NOT NULL,
                project_id INTEGER REFERENCES projects(id),
                file_path TEXT,
                title TEXT,
                cwd TEXT,
                primary_model TEXT,
                started_at TEXT,
                ended_at TEXT,
                message_count INTEGER NOT NULL DEFAULT 0,
                user_turns INTEGER NOT NULL DEFAULT 0,
                assistant_turns INTEGER NOT NULL DEFAULT 0,
                tool_call_count INTEGER NOT NULL DEFAULT 0,
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                cache_write_tokens INTEGER NOT NULL DEFAULT 0,
                estimated_cost_usd REAL NOT NULL DEFAULT 0.0,
                correction_signals INTEGER NOT NULL DEFAULT 0,
                error_signals INTEGER NOT NULL DEFAULT 0,
                raw_meta_json TEXT
            );
            CREATE TABLE events (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                seq INTEGER NOT NULL,
                timestamp TEXT,
                role TEXT NOT NULL,
                event_type TEXT NOT NULL,
                model TEXT,
                content TEXT,
                tool_name TEXT,
                is_error INTEGER NOT NULL DEFAULT 0,
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                cache_read_tokens INTEGER NOT NULL DEFAULT 0,
                cache_write_tokens INTEGER NOT NULL DEFAULT 0,
                UNIQUE(session_id, seq)
            );
            CREATE TABLE tasks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                project_id INTEGER,
                title TEXT NOT NULL DEFAULT '',
                objective TEXT,
                category TEXT,
                complexity TEXT,
                status TEXT NOT NULL DEFAULT 'inconclusive',
                verification_coverage REAL NOT NULL DEFAULT 0.0,
                created_at TEXT NOT NULL DEFAULT '',
                updated_at TEXT NOT NULL DEFAULT '',
                task_key TEXT,
                session_id TEXT,
                event_start_seq INTEGER,
                event_end_seq INTEGER,
                source_name TEXT,
                model_configs_json TEXT NOT NULL DEFAULT '[]',
                requirements_json TEXT NOT NULL DEFAULT '[]',
                technologies_json TEXT NOT NULL DEFAULT '[]',
                components_json TEXT NOT NULL DEFAULT '[]',
                attempt_count INTEGER NOT NULL DEFAULT 1,
                human_interventions_json TEXT NOT NULL DEFAULT '[]',
                failure_categories_json TEXT NOT NULL DEFAULT '[]',
                resolution_evidence_json TEXT NOT NULL DEFAULT '{}',
                outcome_classification TEXT NOT NULL DEFAULT 'inconclusive',
                reusability TEXT NOT NULL DEFAULT 'unknown',
                verification_readiness_json TEXT NOT NULL DEFAULT '{}',
                confidence REAL NOT NULL DEFAULT 0.0,
                confidence_rationale TEXT,
                provenance_json TEXT NOT NULL DEFAULT '{}',
                semantic_status TEXT NOT NULL DEFAULT 'unanalyzed',
                semantic_result_json TEXT,
                analysis_cache_key TEXT
            );
            CREATE TABLE analysis_cache (
                content_hash TEXT PRIMARY KEY,
                prompt_version TEXT NOT NULL,
                model TEXT NOT NULL,
                result_json TEXT NOT NULL,
                created_at TEXT NOT NULL
            );
            ",
        )
        .unwrap();
        conn
    }

    fn insert_session(
        conn: &Connection,
        id: &str,
        title: &str,
        started_at: Option<&str>,
        cost: f64,
    ) {
        conn.execute(
            "INSERT INTO sessions (id, source_name, title, started_at, ended_at, estimated_cost_usd)
             VALUES (?1, 'claude_code', ?2, ?3, ?3, ?4)",
            params![id, title, started_at, cost],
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
        input_tokens: i64,
        cache_read_tokens: i64,
    ) {
        conn.execute(
            "INSERT INTO events (session_id, seq, timestamp, role, event_type, content, tool_name,
                is_error, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, 0)",
            params![
                session_id,
                seq,
                timestamp,
                role,
                event_type,
                content,
                tool_name,
                if is_error { 1 } else { 0 },
                input_tokens,
                cache_read_tokens
            ],
        )
        .unwrap();
    }

    fn capability<'a>(fp: &'a WorkloadFingerprint, key: &str) -> &'a CapabilitySummary {
        fp.capabilities
            .iter()
            .find(|cap| cap.capability == key)
            .unwrap_or_else(|| panic!("missing capability {key}"))
    }

    fn suite<'a>(fp: &'a WorkloadFingerprint, suite_type: &str) -> &'a SuiteRecommendation {
        fp.suites
            .iter()
            .find(|suite| suite.suite_type == suite_type)
            .unwrap_or_else(|| panic!("missing suite {suite_type}"))
    }

    fn top_weight(fp: &WorkloadFingerprint, suite_type: &str) -> String {
        suite(fp, suite_type)
            .capability_weights
            .iter()
            .max_by(|a, b| a.1.partial_cmp(b.1).unwrap_or(std::cmp::Ordering::Equal))
            .map(|(key, _)| key.clone())
            .unwrap()
    }

    #[test]
    fn active_time_caps_large_gaps_at_120_seconds() {
        let events = vec![
            LoadedEvent {
                event_id: 1,
                session_id: "s".to_string(),
                seq: 1,
                timestamp: Some("2026-01-01T10:00:00Z".to_string()),
                role: "user".to_string(),
                event_type: "message".to_string(),
                model: None,
                content: "first".to_string(),
                tool_name: None,
                is_error: false,
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            },
            LoadedEvent {
                event_id: 2,
                session_id: "s".to_string(),
                seq: 2,
                timestamp: Some("2026-01-01T13:00:00Z".to_string()),
                role: "assistant".to_string(),
                event_type: "message".to_string(),
                model: None,
                content: "second".to_string(),
                tool_name: None,
                is_error: false,
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
            },
        ];
        assert_eq!(compute_active_time(&events), 120.0);
    }

    #[test]
    fn multi_task_session_decomposes_into_capabilities() {
        let conn = test_conn();
        insert_session(
            &conn,
            "s_multi",
            "Mixed session",
            Some("2026-01-01T10:00:00Z"),
            1.0,
        );
        insert_event(
            &conn,
            "s_multi",
            1,
            "2026-01-01T10:00:00Z",
            "user",
            "message",
            "Transform CSV exports into JSON aggregates for the monthly report",
            None,
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_multi",
            2,
            "2026-01-01T10:01:00Z",
            "assistant",
            "tool_use",
            "{\"command\":\"python transform_csv.py\"}",
            Some("Bash"),
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_multi",
            3,
            "2026-01-01T10:02:00Z",
            "tool",
            "tool_result",
            "wrote aggregates.json",
            Some("Bash"),
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_multi",
            4,
            "2026-01-01T12:30:00Z",
            "user",
            "message",
            "Now fix the crash bug in the parser when input is empty",
            None,
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_multi",
            5,
            "2026-01-01T12:31:00Z",
            "assistant",
            "tool_use",
            "{\"file_path\":\"src/parser.rs\"}",
            Some("Edit"),
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_multi",
            6,
            "2026-01-01T12:32:00Z",
            "tool",
            "tool_result",
            "Traceback (most recent call last): ValueError",
            Some("Edit"),
            true,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_multi",
            7,
            "2026-01-01T12:33:00Z",
            "assistant",
            "message",
            "Fixed the parser crash.",
            None,
            false,
            0,
            0,
        );

        let fp = compute_workload_fingerprint(&conn, None, None).unwrap();
        assert_eq!(fp.method, "deterministic");
        assert_eq!(fp.sessions_analyzed, 1);
        assert_eq!(fp.episodes_analyzed, 2);
        assert!(capability(&fp, CAPABILITY_DATA_TRANSFORMATION).episode_count >= 1);
        assert!(capability(&fp, CAPABILITY_DEBUGGING_REPAIR).episode_count >= 1);
    }

    #[test]
    fn deterministic_fingerprint_builds_all_four_suites() {
        let conn = test_conn();

        // Data transformation: two episodes, one with a huge timestamp gap.
        insert_session(
            &conn,
            "s_data1",
            "CSV report",
            Some("2026-01-01T09:00:00Z"),
            1.0,
        );
        insert_event(
            &conn,
            "s_data1",
            1,
            "2026-01-01T09:00:00Z",
            "user",
            "message",
            "Transform CSV exports into JSON aggregates for the monthly report",
            None,
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_data1",
            2,
            "2026-01-01T11:30:00Z",
            "assistant",
            "message",
            "Created aggregates.json",
            None,
            false,
            0,
            0,
        );
        insert_session(
            &conn,
            "s_data2",
            "ETL cleanup",
            Some("2026-01-02T09:00:00Z"),
            1.0,
        );
        insert_event(
            &conn,
            "s_data2",
            1,
            "2026-01-02T09:00:00Z",
            "user",
            "message",
            "Normalize the dataset and export a clean data CSV",
            None,
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_data2",
            2,
            "2026-01-02T09:00:30Z",
            "assistant",
            "message",
            "Done",
            None,
            false,
            0,
            0,
        );

        // Business logic: expensive feature work.
        insert_session(
            &conn,
            "s_business",
            "Checkout feature",
            Some("2026-01-03T09:00:00Z"),
            4.0,
        );
        insert_event(
            &conn,
            "s_business",
            1,
            "2026-01-03T09:00:00Z",
            "user",
            "message",
            "Implement checkout endpoint for order billing",
            None,
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_business",
            2,
            "2026-01-03T09:05:00Z",
            "assistant",
            "tool_use",
            "{\"file_path\":\"src/checkout.rs\"}",
            Some("Edit"),
            false,
            0,
            0,
        );

        // Debugging repair: friction from corrections and recurring errors.
        insert_session(
            &conn,
            "s_debug",
            "Parser crash",
            Some("2026-01-04T09:00:00Z"),
            2.0,
        );
        insert_event(
            &conn,
            "s_debug",
            1,
            "2026-01-04T09:00:00Z",
            "user",
            "message",
            "Fix the crash bug in the parser",
            None,
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_debug",
            2,
            "2026-01-04T09:01:00Z",
            "tool",
            "tool_result",
            "error: could not compile parser",
            Some("Bash"),
            true,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_debug",
            3,
            "2026-01-04T09:02:00Z",
            "tool",
            "tool_result",
            "error: could not compile parser",
            Some("Bash"),
            true,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_debug",
            4,
            "2026-01-04T09:03:00Z",
            "user",
            "message",
            "still failing",
            None,
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_debug",
            5,
            "2026-01-04T09:04:00Z",
            "user",
            "message",
            "No, that's wrong",
            None,
            false,
            0,
            0,
        );

        // Repository navigation: read-heavy exploration.
        insert_session(
            &conn,
            "s_repo",
            "Explore parser",
            Some("2026-01-05T09:00:00Z"),
            1.0,
        );
        insert_event(
            &conn,
            "s_repo",
            1,
            "2026-01-05T09:00:00Z",
            "user",
            "message",
            "Explain where is the parser module and locate the files",
            None,
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_repo",
            2,
            "2026-01-05T09:01:00Z",
            "assistant",
            "tool_use",
            "{\"file_path\":\"src/parser.rs\"}",
            Some("Read"),
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_repo",
            3,
            "2026-01-05T09:02:00Z",
            "assistant",
            "tool_use",
            "{\"file_path\":\"src/parser.rs\"}",
            Some("Read"),
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_repo",
            4,
            "2026-01-05T09:03:00Z",
            "assistant",
            "tool_use",
            "{\"pattern\":\"parse\"}",
            Some("Grep"),
            false,
            0,
            0,
        );

        // Context utilization: continuation and large cache reads.
        insert_session(
            &conn,
            "s_context",
            "Continue dashboard work",
            Some("2026-01-06T09:00:00Z"),
            1.0,
        );
        insert_event(
            &conn,
            "s_context",
            1,
            "2026-01-06T09:00:00Z",
            "user",
            "message",
            "Continue from the previous context and update the dashboard based on existing work",
            None,
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_context",
            2,
            "2026-01-06T09:01:00Z",
            "user",
            "message",
            "continue",
            None,
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_context",
            3,
            "2026-01-06T09:02:00Z",
            "user",
            "message",
            "please continue",
            None,
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_context",
            4,
            "2026-01-06T09:03:00Z",
            "assistant",
            "message",
            "Using prior context",
            None,
            false,
            1000,
            50_000,
        );

        // Constraint adherence: refactor with explicit constraints.
        insert_session(
            &conn,
            "s_constraint",
            "Constrained refactor",
            Some("2026-01-07T09:00:00Z"),
            1.0,
        );
        insert_event(
            &conn,
            "s_constraint",
            1,
            "2026-01-07T09:00:00Z",
            "user",
            "message",
            "Refactor parser module without changing the public API and keep all existing tests passing",
            None,
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_constraint",
            2,
            "2026-01-07T09:01:00Z",
            "assistant",
            "message",
            "Refactored with no public API changes",
            None,
            false,
            0,
            0,
        );

        let fp = compute_workload_fingerprint(&conn, None, None).unwrap();
        assert_eq!(fp.method, "deterministic");
        assert_eq!(fp.capabilities.len(), 6);
        for key in P0_CAPABILITIES {
            let cap = capability(&fp, key);
            assert!(cap.frequency_share >= 0.0 && cap.frequency_share <= 1.0);
            assert!(cap.cost_share >= 0.0 && cap.cost_share <= 1.0);
            assert!(cap.friction_rate >= 0.0 && cap.friction_rate <= 1.0);
            assert!(cap.label.len() > 3);
        }
        let frequency_sum: f64 = fp.capabilities.iter().map(|c| c.frequency_share).sum();
        assert!((frequency_sum - 1.0).abs() < 1e-9);
        let cost_sum: f64 = fp.capabilities.iter().map(|c| c.cost_share).sum();
        assert!((cost_sum - 1.0).abs() < 1e-9);

        assert_eq!(
            capability(&fp, CAPABILITY_DATA_TRANSFORMATION).episode_count,
            2
        );
        assert_eq!(capability(&fp, CAPABILITY_BUSINESS_LOGIC).episode_count, 1);
        assert_eq!(
            capability(&fp, CAPABILITY_DEBUGGING_REPAIR).episode_count,
            1
        );
        assert_eq!(capability(&fp, CAPABILITY_REPO_NAVIGATION).episode_count, 1);
        assert_eq!(
            capability(&fp, CAPABILITY_CONTEXT_UTILIZATION).episode_count,
            1
        );
        assert_eq!(
            capability(&fp, CAPABILITY_CONSTRAINT_ADHERENCE).episode_count,
            1
        );

        // Bounded active time: the 2.5 hour gap contributes only 120 seconds.
        let data_active = capability(&fp, CAPABILITY_DATA_TRANSFORMATION).active_time_secs;
        assert!(data_active >= 120.0);
        assert!(data_active < 400.0);

        // Debugging friction includes two provenance-filtered corrections plus recurring errors.
        let debug = capability(&fp, CAPABILITY_DEBUGGING_REPAIR);
        assert!(debug.friction_rate > 0.0);
        assert!(debug.evidence_refs.iter().all(|r| r.starts_with('E')));

        assert_eq!(fp.suites.len(), 4);
        for suite_type in [
            "daily_driver",
            "pain_points",
            "expensive_work",
            "context_efficiency",
        ] {
            let suite_rec = suite(&fp, suite_type);
            assert_eq!(suite_rec.capability_weights.len(), 6);
            let weight_sum: f64 = suite_rec.capability_weights.values().sum();
            assert!((weight_sum - 1.0).abs() < 1e-9);
            assert!(suite_rec.recommended_task_count > 0);
        }

        assert_eq!(
            top_weight(&fp, "daily_driver"),
            CAPABILITY_DATA_TRANSFORMATION
        );
        assert_eq!(top_weight(&fp, "pain_points"), CAPABILITY_DEBUGGING_REPAIR);
        assert_eq!(top_weight(&fp, "expensive_work"), CAPABILITY_BUSINESS_LOGIC);

        let context_weights = &suite(&fp, "context_efficiency").capability_weights;
        let context_target_sum = context_weights[CAPABILITY_REPO_NAVIGATION]
            + context_weights[CAPABILITY_CONTEXT_UTILIZATION]
            + context_weights[CAPABILITY_CONSTRAINT_ADHERENCE];
        assert!(context_target_sum > 0.8);
        assert!(
            context_weights[CAPABILITY_REPO_NAVIGATION]
                > context_weights[CAPABILITY_BUSINESS_LOGIC]
        );
    }

    #[test]
    fn empty_database_and_missing_metadata_are_explicit_in_coverage() {
        let conn = test_conn();
        let fp =
            compute_workload_fingerprint(&conn, Some("2026-01-01"), Some("2026-01-31")).unwrap();
        assert_eq!(fp.method, "deterministic");
        assert_eq!(fp.sessions_analyzed, 0);
        assert_eq!(fp.episodes_analyzed, 0);
        assert_eq!(fp.capabilities.len(), 6);
        assert!(fp.capabilities.iter().all(|cap| cap.episode_count == 0));
        assert_eq!(fp.suites.len(), 4);
        assert_eq!(fp.coverage.total_sessions, 0);
        assert_eq!(fp.coverage.unclassified_episodes, 0);
        assert_eq!(fp.coverage.episode_coverage_ratio, 0.0);
        assert!(fp
            .notes
            .iter()
            .any(|note| note.contains("No sessions matched")));

        // Session with missing timestamp metadata and no events.
        conn.execute(
            "INSERT INTO sessions (id, source_name, title, started_at, estimated_cost_usd)
             VALUES ('s_missing', 'claude_code', 'Orphan', NULL, 0.0)",
            [],
        )
        .unwrap();
        let fp = compute_workload_fingerprint(&conn, None, None).unwrap();
        assert_eq!(fp.sessions_analyzed, 1);
        assert_eq!(fp.episodes_analyzed, 0);
        assert_eq!(fp.coverage.total_sessions, 1);
        assert_eq!(fp.coverage.sessions_missing_metadata, 1);
        assert_eq!(fp.coverage.sessions_with_metadata, 0);
        assert_eq!(fp.coverage.unclassified_sessions, 1);
        assert_eq!(fp.coverage.unclassified_session_ids, vec!["s_missing"]);
        assert_eq!(fp.coverage.missing_metadata_session_ids, vec!["s_missing"]);
        assert_eq!(fp.suites.len(), 4);
    }

    #[test]
    fn unclassifiable_episode_and_unknown_outcome_stay_unknown() {
        let conn = test_conn();
        insert_session(
            &conn,
            "s_unknown",
            "Ambiguous chat",
            Some("2026-01-08T09:00:00Z"),
            0.5,
        );
        insert_event(
            &conn,
            "s_unknown",
            1,
            "2026-01-08T09:00:00Z",
            "user",
            "message",
            "hello",
            None,
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_unknown",
            2,
            "2026-01-08T09:00:05Z",
            "assistant",
            "message",
            "Hi there",
            None,
            false,
            0,
            0,
        );

        let fp = compute_workload_fingerprint(&conn, None, None).unwrap();
        assert_eq!(fp.episodes_analyzed, 1);
        assert_eq!(fp.coverage.classified_episodes, 0);
        assert_eq!(fp.coverage.unclassified_episodes, 1);
        assert_eq!(fp.coverage.unclassified_sessions, 1);
        assert_eq!(fp.coverage.unclassified_session_ids, vec!["s_unknown"]);
        assert!(fp.capabilities.iter().all(|cap| cap.episode_count == 0));
        assert!(fp
            .notes
            .iter()
            .any(|note| note.contains("outcomes are never inferred")));
        let serialized = serde_json::to_string(&fp).unwrap();
        assert!(!serialized.contains("claimed_resolved"));
        assert!(!serialized.contains("verified_pass"));
    }

    struct TestWorkloadBackend {
        response: Mutex<Option<String>>,
        calls: AtomicUsize,
        requests: Mutex<Vec<CompletionRequest>>,
    }

    impl TestWorkloadBackend {
        fn new(response: Option<String>) -> Self {
            Self {
                response: Mutex::new(response),
                calls: AtomicUsize::new(0),
                requests: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }

        fn last_request(&self) -> Option<CompletionRequest> {
            self.requests.lock().unwrap().last().cloned()
        }
    }

    impl SemanticBackend for TestWorkloadBackend {
        fn backend_name(&self) -> &'static str {
            "test_workload"
        }

        fn complete<'a>(
            &'a self,
            request: CompletionRequest,
            cancel: &'a CancellationToken,
        ) -> BoxFuture<'a, Result<CompletionResponse>> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                self.requests.lock().unwrap().push(request.clone());
                if cancel.is_cancelled() {
                    return Err(anyhow::anyhow!("cancelled"));
                }
                let content = if let Some(custom) = self.response.lock().unwrap().clone() {
                    custom
                } else {
                    let first = request.allowed_event_ids.first().copied().unwrap_or(1);
                    json!({
                        "capability": CAPABILITY_REPO_NAVIGATION,
                        "constraints": [
                            {"text": "Keep scope small", "evidence_refs": [format!("E{first}")]}
                        ],
                        "evidence_refs": [format!("E{first}")],
                        "confidence": 0.8,
                        "rationale": "Synthetic test classification"
                    })
                    .to_string()
                };
                Ok(CompletionResponse {
                    content,
                    usage: TokenUsage::default(),
                    finish_reason: Some("stop".to_string()),
                    model: "test-model".to_string(),
                    latency_ms: 1,
                    cost_usd: None,
                })
            })
        }
    }

    fn ambiguous_session_conn() -> Connection {
        let conn = test_conn();
        insert_session(
            &conn,
            "s_refine",
            "Ambiguous",
            Some("2026-01-09T09:00:00Z"),
            1.0,
        );
        insert_event(
            &conn,
            "s_refine",
            1,
            "2026-01-09T09:00:00Z",
            "user",
            "message",
            "hello sk-1234567890abcdefghij email dev@example.com at C:\\Users\\Alice\\repo",
            None,
            false,
            0,
            0,
        );
        insert_event(
            &conn,
            "s_refine",
            2,
            "2026-01-09T09:00:05Z",
            "assistant",
            "message",
            "Sure",
            None,
            false,
            0,
            0,
        );
        conn
    }

    #[tokio::test]
    async fn semantic_refinement_redacts_classifies_and_caches() {
        let db = Arc::new(Mutex::new(ambiguous_session_conn()));
        let backend = TestWorkloadBackend::new(None);
        let cancel = CancellationToken::new();
        let fp =
            refine_workload_fingerprint(db.clone(), &backend, "test-model", None, None, &cancel)
                .await
                .unwrap();
        assert_eq!(fp.method, "semantic_refined");
        assert_eq!(backend.calls(), 1);
        let repo = capability(&fp, CAPABILITY_REPO_NAVIGATION);
        assert_eq!(repo.episode_count, 1);
        assert!(repo.evidence_refs.iter().all(|r| r.starts_with('E')));
        assert_eq!(fp.coverage.classified_episodes, 1);

        let request = backend.last_request().unwrap();
        let sent = request
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(!sent.contains("sk-1234567890abcdefghij"));
        assert!(!sent.contains("dev@example.com"));
        assert!(!sent.contains("Alice"));
        assert_eq!(request.schema_name, WORKLOAD_REFINE_SCHEMA_NAME);

        let cache_count: i64 = {
            let conn = db.lock().unwrap();
            conn.query_row("SELECT COUNT(*) FROM analysis_cache", [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(cache_count, 1);

        // Second call uses the cache and does not call the backend again.
        let fp2 =
            refine_workload_fingerprint(db.clone(), &backend, "test-model", None, None, &cancel)
                .await
                .unwrap();
        assert_eq!(fp2.method, "semantic_refined");
        assert_eq!(backend.calls(), 1);
        assert_eq!(
            capability(&fp2, CAPABILITY_REPO_NAVIGATION).episode_count,
            1
        );
    }

    #[tokio::test]
    async fn semantic_refinement_never_hallucinates_unknown_or_outcomes() {
        // Model explicitly returns unknown: episode stays unclassified.
        let db = Arc::new(Mutex::new(ambiguous_session_conn()));
        let first_id = {
            let conn = db.lock().unwrap();
            conn.query_row("SELECT MIN(id) FROM events", [], |r| r.get::<_, i64>(0))
                .unwrap()
        };
        let unknown_response = json!({
            "capability": "unknown",
            "constraints": [],
            "evidence_refs": [format!("E{first_id}")],
            "confidence": 0.2,
            "rationale": "Insufficient evidence"
        })
        .to_string();
        let backend = TestWorkloadBackend::new(Some(unknown_response));
        let cancel = CancellationToken::new();
        let fp =
            refine_workload_fingerprint(db.clone(), &backend, "test-model", None, None, &cancel)
                .await
                .unwrap();
        assert_eq!(fp.method, "semantic_refined");
        assert!(fp.capabilities.iter().all(|cap| cap.episode_count == 0));
        assert_eq!(fp.coverage.unclassified_episodes, 1);

        // Model tries to add an outcome field: strict schema rejects it and the
        // deterministic unknown result remains unknown.
        let db2 = Arc::new(Mutex::new(ambiguous_session_conn()));
        let bad_response = json!({
            "capability": CAPABILITY_REPO_NAVIGATION,
            "constraints": [],
            "evidence_refs": [format!("E{first_id}")],
            "confidence": 0.9,
            "rationale": "Trying to assert an outcome",
            "outcome": "claimed_resolved"
        })
        .to_string();
        let backend2 = TestWorkloadBackend::new(Some(bad_response));
        let fp2 =
            refine_workload_fingerprint(db2.clone(), &backend2, "test-model", None, None, &cancel)
                .await
                .unwrap();
        assert_eq!(fp2.method, "semantic_refined");
        assert!(fp2.capabilities.iter().all(|cap| cap.episode_count == 0));
        assert_eq!(fp2.coverage.unclassified_episodes, 1);
        assert!(fp2
            .notes
            .iter()
            .any(|note| note.contains("output rejected")));
    }
}
