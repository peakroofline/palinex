#![allow(
    dead_code,
    clippy::too_many_arguments,
    clippy::useless_format,
    clippy::field_reassign_with_default,
    clippy::write_literal,
    clippy::derivable_impls,
    clippy::manual_range_contains,
    clippy::if_same_then_else,
    clippy::type_complexity,
    clippy::manual_flatten,
    clippy::needless_range_loop,
    clippy::manual_unwrap_or_default
)]

pub mod followup;
pub mod output_budget;
pub mod repeated_reads;
pub mod schema;
pub mod setup_failures;

#[allow(unused_imports)]
pub use output_budget::{
    analyze_output_budgets, OutputBudgetGroup, OutputBudgetGroupKey, OutputBudgetMetrics,
};
#[allow(unused_imports)]
pub use repeated_reads::{analyze_repeated_reads, RepeatedReadFinding, RepeatedReadIntervention};
#[allow(unused_imports)]
pub use schema::{
    build_config_suggestion, is_known_palinex_config_key, Confidence, ConfigSuggestion,
    FollowupAssessment, FollowupStatus, Recommendation, RecommendationCategory,
    RecommendationState, RemediationReport, KNOWN_PALINEX_SOURCES,
};
#[allow(unused_imports)]
pub use setup_failures::{
    analyze_setup_failures, analyze_verification_friction, RecoveryRecipe, SetupFailureFinding,
    VerificationFrictionFinding,
};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::collections::{BTreeMap, BTreeSet};

use schema::{push_unique, stable_recommendation_id, Candidate as CandidateRecord};

const REMEDIATION_MIGRATION: &str = include_str!("../../migrations/013_remediation.sql");

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Idempotently create the remediation tables/indexes on the given connection.
pub fn ensure_remediation_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(REMEDIATION_MIGRATION)
        .context("failed to apply remediation schema (013_remediation.sql)")
}

/// Recompute deterministic candidates from local evidence and upsert them.
/// Dismissed recommendations stay dismissed; resolved recommendations reopen to
/// `regressed` only when newer eligible observations exist after `updated_at`.
pub fn refresh_recommendations(
    conn: &Connection,
    project_id: Option<i64>,
) -> Result<RemediationReport> {
    ensure_remediation_tables(conn)?;
    let generated_at = now_rfc3339();
    let scope_pid = match project_id {
        Some(pid) => Some(canonical_project_id(conn, pid)?),
        None => None,
    };

    let mut by_id: BTreeMap<String, CandidateRecord> = BTreeMap::new();
    // Output-budget findings are global Arena findings.
    for candidate in output_budget::detect_output_budget_candidates(conn)? {
        by_id
            .entry(candidate.recommendation_id.clone())
            .or_insert(candidate);
    }
    for candidate in setup_failures::detect_setup_failure_candidates(conn, scope_pid)? {
        by_id
            .entry(candidate.recommendation_id.clone())
            .or_insert(candidate);
    }
    for candidate in repeated_reads::detect_repeated_read_candidates(conn, scope_pid)? {
        by_id
            .entry(candidate.recommendation_id.clone())
            .or_insert(candidate);
    }
    for candidate in setup_failures::detect_verification_friction_candidates(conn, scope_pid)? {
        by_id
            .entry(candidate.recommendation_id.clone())
            .or_insert(candidate);
    }

    for candidate in by_id.values() {
        upsert_candidate(conn, candidate, &generated_at)?;
    }

    let stored = list_recommendations_internal(conn, scope_pid, true, usize::MAX)?;
    // Keep the report scoped to recommendations touched or relevant to the refresh
    // scope so global refreshes do not hide project rows.
    let report_rows: Vec<Recommendation> = stored
        .into_iter()
        .filter(|rec| {
            scope_pid.is_none()
                || rec.project_id.is_none()
                || rec.project_id == scope_pid
                || by_id.contains_key(&rec.recommendation_id)
        })
        .collect();
    let summary = summarize_report(&report_rows, by_id.len());
    Ok(RemediationReport {
        generated_at,
        project_id,
        recommendations: report_rows,
        summary,
    })
}

/// List stored recommendations. `project_id = Some(pid)` returns that project's
/// recommendations plus global (`project_id IS NULL`) recommendations.
pub fn list_recommendations(
    conn: &Connection,
    project_id: Option<i64>,
    include_dismissed: bool,
    limit: usize,
) -> Result<Vec<Recommendation>> {
    ensure_remediation_tables(conn)?;
    let scope_pid = match project_id {
        Some(pid) => Some(canonical_project_id(conn, pid)?),
        None => None,
    };
    list_recommendations_internal(conn, scope_pid, include_dismissed, limit)
}

/// Load one recommendation by its stable ID.
pub fn get_recommendation(
    conn: &Connection,
    recommendation_id: &str,
) -> Result<Option<Recommendation>> {
    ensure_remediation_tables(conn)?;
    load_recommendation(conn, recommendation_id)
}

/// Explicitly change lifecycle state. Reactivating a dismissed recommendation
/// is done by setting it to any non-dismissed state.
pub fn set_recommendation_state(
    conn: &Connection,
    recommendation_id: &str,
    new_state: RecommendationState,
) -> Result<Option<Recommendation>> {
    ensure_remediation_tables(conn)?;
    let now = now_rfc3339();
    let changed = conn.execute(
        "UPDATE remediation_recommendations
         SET state = ?2, updated_at = ?3
         WHERE recommendation_id = ?1",
        params![recommendation_id, new_state.as_str(), now],
    )?;
    if changed == 0 {
        return Ok(None);
    }
    load_recommendation(conn, recommendation_id)
}

/// Measure follow-up for a stored recommendation against newer observations.
pub fn evaluate_followup(
    conn: &Connection,
    recommendation_id: &str,
) -> Result<Option<FollowupAssessment>> {
    ensure_remediation_tables(conn)?;
    followup::evaluate_followup(conn, recommendation_id)
}

// ---------------------------------------------------------------------------
// Upsert + lifecycle
// ---------------------------------------------------------------------------

fn upsert_candidate(conn: &Connection, candidate: &CandidateRecord, now: &str) -> Result<()> {
    let existing = load_recommendation(conn, &candidate.recommendation_id)?;
    let evidence_json = serde_json::to_string(&candidate.evidence_refs)?;
    let config_json = candidate
        .config_suggestion
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;
    let baseline_json = candidate
        .baseline_metric
        .as_ref()
        .map(serde_json::to_string)
        .transpose()?;

    let Some(existing) = existing else {
        conn.execute(
            "INSERT INTO remediation_recommendations (
                recommendation_id, category, project_id, harness_scope, model_provider_scope,
                problem_description, evidence_refs_json, eligible_population, observation_period,
                observed_impact, proposed_intervention, config_suggestion_json,
                expected_tradeoffs, verification_method, confidence, state,
                baseline_metric_json, followup_status, followup_summary, recurrence_count,
                created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                ?17, NULL, NULL, 1, ?18, ?18
             )",
            params![
                candidate.recommendation_id,
                candidate.category.as_str(),
                candidate.project_id,
                candidate.harness_scope,
                candidate.model_provider_scope,
                candidate.problem_description,
                evidence_json,
                candidate.eligible_population,
                candidate.observation_period,
                candidate.observed_impact,
                candidate.proposed_intervention,
                config_json,
                candidate.expected_tradeoffs,
                candidate.verification_method,
                candidate.confidence.as_str(),
                candidate.state.as_str(),
                baseline_json,
                now,
            ],
        )?;
        return Ok(());
    };

    match existing.state {
        RecommendationState::Dismissed => {
            // Dismissed recommendations stay dismissed across refreshes. Keep
            // the existing state and follow-up history while refreshing evidence.
            update_candidate_fields(
                conn,
                candidate,
                &evidence_json,
                &config_json,
                &baseline_json,
                RecommendationState::Dismissed,
                existing.followup_status,
                existing.followup_summary.as_deref(),
                existing.recurrence_count,
                now,
            )?;
        }
        RecommendationState::Resolved => {
            let recurring = is_newer_observation(
                candidate.latest_observation_at.as_deref(),
                Some(existing.updated_at.as_str()),
            );
            if recurring {
                let summary = format!(
                    "Reopened: the problem recurred in eligible observations after {}.",
                    existing.updated_at
                );
                update_candidate_fields(
                    conn,
                    candidate,
                    &evidence_json,
                    &config_json,
                    &baseline_json,
                    RecommendationState::Regressed,
                    Some(FollowupStatus::Regressed),
                    Some(&summary),
                    existing.recurrence_count + 1,
                    now,
                )?;
            }
            // Otherwise keep the resolved row untouched so its resolution
            // timestamp remains the baseline for future recurrence checks.
        }
        RecommendationState::Accepted => {
            update_candidate_fields(
                conn,
                candidate,
                &evidence_json,
                &config_json,
                &baseline_json,
                RecommendationState::Accepted,
                existing.followup_status,
                existing.followup_summary.as_deref(),
                existing.recurrence_count,
                now,
            )?;
        }
        RecommendationState::Regressed => {
            update_candidate_fields(
                conn,
                candidate,
                &evidence_json,
                &config_json,
                &baseline_json,
                RecommendationState::Regressed,
                existing.followup_status,
                existing.followup_summary.as_deref(),
                existing.recurrence_count,
                now,
            )?;
        }
        _ => {
            update_candidate_fields(
                conn,
                candidate,
                &evidence_json,
                &config_json,
                &baseline_json,
                candidate.state,
                existing.followup_status,
                existing.followup_summary.as_deref(),
                existing.recurrence_count,
                now,
            )?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn update_candidate_fields(
    conn: &Connection,
    candidate: &CandidateRecord,
    evidence_json: &str,
    config_json: &Option<String>,
    baseline_json: &Option<String>,
    state: RecommendationState,
    followup_status: Option<FollowupStatus>,
    followup_summary: Option<&str>,
    recurrence_count: i64,
    updated_at: &str,
) -> Result<()> {
    conn.execute(
        "UPDATE remediation_recommendations SET
            category = ?2,
            project_id = ?3,
            harness_scope = ?4,
            model_provider_scope = ?5,
            problem_description = ?6,
            evidence_refs_json = ?7,
            eligible_population = ?8,
            observation_period = ?9,
            observed_impact = ?10,
            proposed_intervention = ?11,
            config_suggestion_json = ?12,
            expected_tradeoffs = ?13,
            verification_method = ?14,
            confidence = ?15,
            state = ?16,
            baseline_metric_json = ?17,
            followup_status = ?18,
            followup_summary = ?19,
            recurrence_count = ?20,
            updated_at = ?21
         WHERE recommendation_id = ?1",
        params![
            candidate.recommendation_id,
            candidate.category.as_str(),
            candidate.project_id,
            candidate.harness_scope,
            candidate.model_provider_scope,
            candidate.problem_description,
            evidence_json,
            candidate.eligible_population,
            candidate.observation_period,
            candidate.observed_impact,
            candidate.proposed_intervention,
            config_json.as_deref(),
            candidate.expected_tradeoffs,
            candidate.verification_method,
            candidate.confidence.as_str(),
            state.as_str(),
            baseline_json.as_deref(),
            followup_status.map(|s| s.as_str()),
            followup_summary,
            recurrence_count,
            updated_at,
        ],
    )?;
    Ok(())
}

fn is_newer_observation(observation_at: Option<&str>, baseline_at: Option<&str>) -> bool {
    let Some(obs) = observation_at.and_then(parse_ts) else {
        return false;
    };
    let Some(base) = baseline_at.and_then(parse_ts) else {
        return false;
    };
    obs > base
}

fn summarize_report(rows: &[Recommendation], refreshed: usize) -> String {
    let mut counts: BTreeMap<&'static str, usize> = BTreeMap::new();
    for rec in rows {
        *counts.entry(rec.state.as_str()).or_insert(0) += 1;
    }
    format!(
        "{} recommendation(s) refreshed; {} stored in scope ({} actionable, {} experimental, {} observed, {} regressed, {} accepted, {} resolved, {} dismissed).",
        refreshed,
        rows.len(),
        counts.get("actionable").copied().unwrap_or(0),
        counts.get("experimental").copied().unwrap_or(0),
        counts.get("observed").copied().unwrap_or(0),
        counts.get("regressed").copied().unwrap_or(0),
        counts.get("accepted").copied().unwrap_or(0),
        counts.get("resolved").copied().unwrap_or(0),
        counts.get("dismissed").copied().unwrap_or(0),
    )
}

// ---------------------------------------------------------------------------
// Storage helpers
// ---------------------------------------------------------------------------

const RECOMMENDATION_COLUMNS: &str = "recommendation_id, category, project_id, harness_scope,
    model_provider_scope, problem_description, evidence_refs_json, eligible_population,
    observation_period, observed_impact, proposed_intervention, config_suggestion_json,
    expected_tradeoffs, verification_method, confidence, state, baseline_metric_json,
    followup_status, followup_summary, recurrence_count, created_at, updated_at";

pub(crate) fn load_recommendation(
    conn: &Connection,
    recommendation_id: &str,
) -> Result<Option<Recommendation>> {
    let sql = format!(
        "SELECT {RECOMMENDATION_COLUMNS} FROM remediation_recommendations WHERE recommendation_id = ?1"
    );
    let row = conn
        .query_row(&sql, params![recommendation_id], map_recommendation_row)
        .optional()?;
    Ok(row)
}

fn list_recommendations_internal(
    conn: &Connection,
    scope_pid: Option<i64>,
    include_dismissed: bool,
    limit: usize,
) -> Result<Vec<Recommendation>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT {RECOMMENDATION_COLUMNS}
         FROM remediation_recommendations
         WHERE (?1 != 0 OR state != 'dismissed')
           AND (?2 IS NULL OR project_id = ?2 OR project_id IS NULL)
         ORDER BY CASE state
             WHEN 'regressed' THEN 0
             WHEN 'actionable' THEN 1
             WHEN 'experimental' THEN 2
             WHEN 'accepted' THEN 3
             WHEN 'observed' THEN 4
             WHEN 'resolved' THEN 5
             ELSE 6 END,
             updated_at DESC,
             recommendation_id ASC
         LIMIT ?3"
    );
    let mut stmt = conn.prepare(&sql)?;
    let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
    let rows = stmt.query_map(
        params![
            if include_dismissed { 1_i64 } else { 0_i64 },
            scope_pid,
            limit_i64
        ],
        map_recommendation_row,
    )?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

fn map_recommendation_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Recommendation> {
    let category_raw: String = row.get(1)?;
    let category = RecommendationCategory::parse(&category_raw).ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(1, "category".to_string(), rusqlite::types::Type::Text)
    })?;
    let evidence_raw: String = row.get(6)?;
    let evidence_refs: Vec<String> = serde_json::from_str(&evidence_raw).unwrap_or_default();
    let config_raw: Option<String> = row.get(11)?;
    let config_suggestion: Option<ConfigSuggestion> = config_raw
        .as_deref()
        .and_then(|raw| serde_json::from_str::<ConfigSuggestion>(raw).ok());
    let confidence_raw: String = row.get(14)?;
    let confidence = Confidence::parse(&confidence_raw).ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(
            14,
            "confidence".to_string(),
            rusqlite::types::Type::Text,
        )
    })?;
    let state_raw: String = row.get(15)?;
    let state = RecommendationState::parse(&state_raw).ok_or_else(|| {
        rusqlite::Error::InvalidColumnType(15, "state".to_string(), rusqlite::types::Type::Text)
    })?;
    let baseline_raw: Option<String> = row.get(16)?;
    let baseline_metric = baseline_raw
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
    let followup_raw: Option<String> = row.get(17)?;
    let followup_status = followup_raw.as_deref().and_then(FollowupStatus::parse);
    Ok(Recommendation {
        recommendation_id: row.get(0)?,
        category,
        project_id: row.get(2)?,
        harness_scope: row.get(3)?,
        model_provider_scope: row.get(4)?,
        problem_description: row.get(5)?,
        evidence_refs,
        eligible_population: row.get(7)?,
        observation_period: row.get(8)?,
        observed_impact: row.get(9)?,
        proposed_intervention: row.get(10)?,
        config_suggestion,
        expected_tradeoffs: row.get(12)?,
        verification_method: row.get(13)?,
        confidence,
        state,
        baseline_metric,
        followup_status,
        followup_summary: row.get(18)?,
        recurrence_count: row.get(19)?,
        created_at: row.get(20)?,
        updated_at: row.get(21)?,
    })
}

pub(crate) fn update_followup(
    conn: &Connection,
    recommendation_id: &str,
    status: FollowupStatus,
    summary: &str,
    new_state: Option<RecommendationState>,
    updated_at: Option<&str>,
) -> Result<()> {
    let current = load_recommendation(conn, recommendation_id)?;
    let Some(current) = current else {
        return Ok(());
    };
    let state = new_state.unwrap_or(current.state);
    let updated = updated_at.unwrap_or(current.updated_at.as_str());
    conn.execute(
        "UPDATE remediation_recommendations
         SET followup_status = ?2, followup_summary = ?3, state = ?4, updated_at = ?5
         WHERE recommendation_id = ?1",
        params![
            recommendation_id,
            status.as_str(),
            summary,
            state.as_str(),
            updated
        ],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Shared time + schema helpers
// ---------------------------------------------------------------------------

pub(crate) fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

pub(crate) fn parse_ts(raw: &str) -> Option<DateTime<Utc>> {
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
        return date.and_hms_opt(0, 0, 0).map(|n| n.and_utc());
    }
    None
}

pub(crate) fn table_columns_set(conn: &Connection, table: &str) -> Result<BTreeSet<String>> {
    if !crate::adapters::table_exists(conn, table)? {
        return Ok(BTreeSet::new());
    }
    let cols = crate::adapters::table_columns(conn, table)?;
    Ok(cols.into_iter().map(|c| c.to_ascii_lowercase()).collect())
}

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

pub(crate) fn load_identity_map(conn: &Connection) -> Result<BTreeMap<i64, i64>> {
    let mut map = BTreeMap::new();
    if !crate::adapters::table_exists(conn, "project_identity")? {
        return Ok(map);
    }
    let mut stmt = conn.prepare("SELECT project_id, canonical_project_id FROM project_identity")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
    for row in rows {
        let (pid, cid) = row?;
        map.insert(pid, cid);
    }
    Ok(map)
}

#[derive(Debug, Clone)]
pub(crate) struct SessionScope {
    pub session_id: String,
    pub project_id: Option<i64>,
    pub source_name: String,
    pub primary_model: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
}

pub(crate) fn load_session_scopes(
    conn: &Connection,
    project_id: Option<i64>,
) -> Result<BTreeMap<String, SessionScope>> {
    let mut out = BTreeMap::new();
    if !crate::adapters::table_exists(conn, "sessions")? {
        return Ok(out);
    }
    let identity = load_identity_map(conn)?;
    let canonicalize =
        |pid: Option<i64>| -> Option<i64> { pid.map(|p| identity.get(&p).copied().unwrap_or(p)) };
    let scope_pid = project_id.map(|p| identity.get(&p).copied().unwrap_or(p));
    let mut stmt = conn.prepare(
        "SELECT id, COALESCE(source_name,''), project_id, primary_model, started_at, ended_at
         FROM sessions",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<i64>>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, Option<String>>(5)?,
        ))
    })?;
    for row in rows {
        let (id, source_name, project_id, primary_model, started_at, ended_at) = row?;
        let canonical_pid = canonicalize(project_id);
        if let Some(scope) = scope_pid {
            if canonical_pid != Some(scope) {
                continue;
            }
        }
        out.insert(
            id.clone(),
            SessionScope {
                session_id: id,
                project_id: canonical_pid,
                source_name,
                primary_model,
                started_at,
                ended_at,
            },
        );
    }
    Ok(out)
}

pub(crate) fn load_project_roots(conn: &Connection) -> Result<BTreeMap<i64, String>> {
    let mut roots = BTreeMap::new();
    if !crate::adapters::table_exists(conn, "projects")? {
        return Ok(roots);
    }
    let identity = load_identity_map(conn)?;
    let mut stmt = conn.prepare("SELECT id, COALESCE(root_path,'') FROM projects")?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
    for row in rows {
        let (id, root) = row?;
        let canonical = identity.get(&id).copied().unwrap_or(id);
        roots.entry(canonical).or_insert(root);
    }
    Ok(roots)
}

#[derive(Debug, Clone)]
pub(crate) struct EventRow {
    pub id: i64,
    pub session_id: String,
    pub seq: i64,
    pub timestamp: Option<String>,
    pub role: String,
    pub event_type: String,
    pub model: Option<String>,
    pub content: String,
    pub tool_name: Option<String>,
    pub is_error: bool,
}

/// All events, with the text of failed tool results only: the text of the
/// whole history is large.
pub(crate) fn load_events_scoped(
    conn: &Connection,
    project_id: Option<i64>,
) -> Result<(Vec<EventRow>, BTreeMap<String, SessionScope>)> {
    let sessions = load_session_scopes(conn, project_id)?;
    if sessions.is_empty() || !crate::adapters::table_exists(conn, "events")? {
        return Ok((Vec::new(), sessions));
    }
    let mut stmt = conn.prepare(
        "SELECT id, session_id, seq, timestamp, COALESCE(role,''), COALESCE(event_type,''),
                model,
                CASE WHEN event_type = 'tool_result' AND is_error <> 0
                     THEN COALESCE(content,'') ELSE '' END,
                tool_name, COALESCE(is_error,0)
         FROM events ORDER BY session_id ASC, seq ASC, id ASC",
    )?;
    let rows = stmt.query_map([], |r| {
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
    let mut out = Vec::new();
    for row in rows {
        let ev = row?;
        if sessions.contains_key(&ev.session_id) {
            out.push(ev);
        }
    }
    Ok((out, sessions))
}

struct ToolEvent {
    id: i64,
    seq: i64,
    timestamp: Option<String>,
    event_type: String,
    content: String,
    tool_name: Option<String>,
    is_error: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct ToolUseInfo {
    pub session_id: String,
    pub project_id: Option<i64>,
    pub source_name: String,
    pub session_model: Option<String>,
    pub event_id: i64,
    pub seq: i64,
    pub timestamp: Option<String>,
    pub tool_name: String,
    /// Kept while there is no result.
    pub content: String,
    pub file_display: Option<String>,
    pub file_key: Option<String>,
    pub command: Option<String>,
    pub is_read: bool,
    pub is_edit: bool,
    pub is_shell: bool,
    pub is_error: bool,
    pub result_event_id: Option<i64>,
    /// Kept for failures and for reads of files.
    pub result_content: Option<String>,
}

pub(crate) fn load_tool_uses(
    conn: &Connection,
    project_id: Option<i64>,
) -> Result<Vec<ToolUseInfo>> {
    let sessions = load_session_scopes(conn, project_id)?;
    if sessions.is_empty() || !crate::adapters::table_exists(conn, "events")? {
        return Ok(Vec::new());
    }
    let roots = load_project_roots(conn)?;

    let mut tc_errors: BTreeMap<(String, i64), i64> = BTreeMap::new();
    if crate::adapters::table_exists(conn, "tool_calls")? {
        let mut stmt =
            conn.prepare("SELECT session_id, event_seq, COALESCE(is_error,0) FROM tool_calls")?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (sid, seq, err) = row?;
            if sessions.contains_key(&sid) {
                tc_errors.insert((sid, seq), err);
            }
        }
    }

    let mut stmt = conn.prepare(
        "SELECT id, seq, timestamp, COALESCE(event_type,''), COALESCE(content,''), tool_name,
                COALESCE(is_error,0)
         FROM events
         WHERE session_id = ?1 AND event_type IN ('tool_use','tool_result')
         ORDER BY seq ASC, id ASC",
    )?;
    let mut out: Vec<ToolUseInfo> = Vec::new();
    for (session_id, scope) in &sessions {
        let root = scope
            .project_id
            .and_then(|pid| roots.get(&pid))
            .map(String::as_str)
            .unwrap_or("");
        let mut pending: Vec<usize> = Vec::new();
        let events = stmt.query_map([session_id], |r| {
            Ok(ToolEvent {
                id: r.get(0)?,
                seq: r.get(1)?,
                timestamp: r.get(2)?,
                event_type: r.get(3)?,
                content: r.get(4)?,
                tool_name: r.get(5)?,
                is_error: r.get::<_, i64>(6)? != 0,
            })
        })?;
        for ev in events {
            let ev = ev?;
            if ev.event_type == "tool_use" {
                let tool_name = ev.tool_name.clone().unwrap_or_default();
                let (file_display, file_key) = match extract_file_path(&ev.content, root) {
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
                    project_id: scope.project_id,
                    source_name: scope.source_name.clone(),
                    session_model: scope.primary_model.clone(),
                    event_id: ev.id,
                    seq: ev.seq,
                    timestamp: ev.timestamp,
                    tool_name,
                    content: ev.content,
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
                let tool = &mut out[idx];
                tool.is_error |= ev.is_error;
                tool.content = String::new();
                tool.result_content = (tool.is_error || tool.is_read).then_some(ev.content);
            }
        }
    }
    Ok(out)
}

pub(crate) fn count_events_after(
    conn: &Connection,
    project_id: Option<i64>,
    after_ts: &str,
) -> Result<i64> {
    let Some(after) = parse_ts(after_ts) else {
        return Ok(0);
    };
    let (events, _) = load_events_scoped(conn, project_id)?;
    let count = events
        .iter()
        .filter(|ev| {
            ev.timestamp
                .as_deref()
                .and_then(parse_ts)
                .is_some_and(|ts| ts > after)
        })
        .count();
    Ok(count as i64)
}

// ---------------------------------------------------------------------------
// Event/tool argument helpers (mirrors existing project_intel conventions)
// ---------------------------------------------------------------------------

pub(crate) fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(3)).collect();
    out.push_str("...");
    out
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

pub(crate) fn extract_file_path(content: &str, project_root: &str) -> Option<(String, String)> {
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

pub(crate) fn extract_command(content: &str) -> Option<String> {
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

pub(crate) fn is_read_tool(tool: &str) -> bool {
    let t = tool.to_ascii_lowercase();
    t.contains("read")
        || t.contains("view_file")
        || t.contains("open_file")
        || t == "cat"
        || t == "view"
        || t == "get_file"
}

pub(crate) fn is_edit_tool(tool: &str) -> bool {
    let t = tool.to_ascii_lowercase();
    t.contains("edit")
        || t.contains("write")
        || t.contains("patch")
        || t.contains("replace")
        || t.contains("create_file")
        || t.contains("apply_patch")
        || t == "notebookedit"
}

pub(crate) fn is_shell_tool(tool: &str) -> bool {
    let t = tool.to_ascii_lowercase();
    t.contains("bash")
        || t.contains("shell")
        || t.contains("exec")
        || t.contains("terminal")
        || t.contains("command")
        || t.contains("powershell")
}

pub(crate) fn to_repo_relative_path(raw: &str, root_path: &str) -> String {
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

pub(crate) fn normalize_command(command: &str) -> String {
    collapse_whitespace(command).trim().to_string()
}

/// Shared evidence reference builder for event/session lists.
pub(crate) fn build_event_refs(
    event_ids: &[i64],
    sessions: &BTreeSet<String>,
    limit: usize,
) -> Vec<String> {
    let mut refs = Vec::new();
    for id in event_ids {
        if refs.len() >= limit {
            break;
        }
        push_unique(&mut refs, format!("event:{id}"));
    }
    for sid in sessions {
        if refs.len() >= limit {
            break;
        }
        push_unique(&mut refs, format!("session:{sid}"));
    }
    refs
}

pub(crate) fn observation_period(first: Option<&str>, last: Option<&str>) -> Option<String> {
    match (first, last) {
        (Some(a), Some(b)) if !a.is_empty() && !b.is_empty() => Some(format!("{a} .. {b}")),
        (Some(a), None) if !a.is_empty() => Some(a.to_string()),
        (None, Some(b)) if !b.is_empty() => Some(b.to_string()),
        _ => None,
    }
}

pub(crate) fn update_observation_bounds(
    first: &mut Option<String>,
    last: &mut Option<String>,
    candidate: Option<&str>,
) {
    let Some(candidate) = candidate.map(str::trim).filter(|s| !s.is_empty()) else {
        return;
    };
    let Some(candidate_ts) = parse_ts(candidate) else {
        return;
    };
    let replace_last = match last.as_deref().and_then(parse_ts) {
        Some(current_ts) => candidate_ts > current_ts,
        None => true,
    };
    if replace_last {
        *last = Some(candidate.to_string());
    }
    let replace_first = match first.as_deref().and_then(parse_ts) {
        Some(current_ts) => candidate_ts < current_ts,
        None => true,
    };
    if replace_first {
        *first = Some(candidate.to_string());
    }
}

/// Deterministic ID helper exposed for detector modules.
pub(crate) fn candidate_id(category: RecommendationCategory, scope_key: &str) -> String {
    stable_recommendation_id(category, scope_key)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db() -> Connection {
        let conn = Connection::open_in_memory().expect("open memory db");
        for sql in [
            include_str!("../../migrations/001_initial.sql"),
            include_str!("../../migrations/002_analytics.sql"),
            include_str!("../../migrations/003_analytics_indexes.sql"),
            include_str!("../../migrations/004_telemetry_integrity.sql"),
            include_str!("../../migrations/005_semantic_intelligence.sql"),
            include_str!("../../migrations/006_optimizer_artifacts.sql"),
            include_str!("../../migrations/007_benchmarks_arena.sql"),
            include_str!("../../migrations/008_environments_lab.sql"),
            include_str!("../../migrations/009_context_ab.sql"),
            include_str!("../../migrations/010_executable_benchmarks.sql"),
            include_str!("../../migrations/011_perf_indexes.sql"),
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

    fn insert_session(
        conn: &Connection,
        id: &str,
        project_id: Option<i64>,
        source: &str,
        started: &str,
    ) {
        conn.execute(
            "INSERT INTO sessions (
                id, source_name, project_id, title, cwd, primary_model, started_at, ended_at,
                user_turns, assistant_turns, tool_call_count, error_signals
             ) VALUES (?1, ?2, ?3, ?4, NULL, 'gpt-5', ?5, ?5, 1, 1, 0, 0)",
            params![id, source, project_id, format!("Session {id}"), started],
        )
        .unwrap();
    }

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

    #[test]
    fn migration_is_idempotent_and_creates_expected_columns() {
        let conn = test_db();
        ensure_remediation_tables(&conn).unwrap();
        ensure_remediation_tables(&conn).unwrap();
        let cols = table_columns_set(&conn, "remediation_recommendations").unwrap();
        for expected in [
            "recommendation_id",
            "category",
            "project_id",
            "harness_scope",
            "model_provider_scope",
            "problem_description",
            "evidence_refs_json",
            "eligible_population",
            "observation_period",
            "observed_impact",
            "proposed_intervention",
            "config_suggestion_json",
            "expected_tradeoffs",
            "verification_method",
            "confidence",
            "state",
            "baseline_metric_json",
            "followup_status",
            "followup_summary",
            "recurrence_count",
            "created_at",
            "updated_at",
        ] {
            assert!(cols.contains(expected), "missing column {expected}");
        }
    }

    #[test]
    fn config_suggestion_accepts_only_known_palinex_keys() {
        assert!(is_known_palinex_config_key("openrouter.chat_model"));
        assert!(is_known_palinex_config_key("sources.claude_code.enabled"));
        assert!(is_known_palinex_config_key("sources.claude_code.paths"));
        assert!(!is_known_palinex_config_key("openrouter.unknown"));
        assert!(!is_known_palinex_config_key("sources.unknown.enabled"));
        assert!(!is_known_palinex_config_key("claude.settings.model"));

        let suggestion = build_config_suggestion(
            "config.toml",
            "openrouter.chat_model",
            Some("\"old/model\""),
            "\"new/model\"",
            vec!["arena_run:1".to_string()],
            "May change cost.",
            "Run a paired Arena replay.",
            None,
        )
        .unwrap();
        assert!(suggestion
            .diff_preview
            .contains("- openrouter.chat_model = \"old/model\""));
        assert!(suggestion
            .diff_preview
            .contains("+ openrouter.chat_model = \"new/model\""));
        assert!(suggestion.revert_instructions.contains("old/model"));

        let err = build_config_suggestion(
            "some-other-tool.json",
            "third_party.unknown",
            None,
            "true",
            vec![],
            "",
            "",
            None,
        );
        assert!(err.is_err());
    }

    #[test]
    fn dismissed_recommendation_stays_dismissed_across_refresh() {
        let conn = test_db();
        insert_project(&conn, 1, "repo", "C:\\repo");
        for (sid, ts) in [
            ("s1", "2026-01-01T10:00:00Z"),
            ("s2", "2026-01-02T10:00:00Z"),
        ] {
            insert_session(&conn, sid, Some(1), "claude_code", ts);
            insert_event(
                &conn,
                sid,
                1,
                ts,
                "tool",
                "tool_result",
                "bash: npm: command not found",
                Some("Bash"),
                true,
            );
        }
        let report = refresh_recommendations(&conn, Some(1)).unwrap();
        let rec = report
            .recommendations
            .iter()
            .find(|r| r.category == RecommendationCategory::RecurringSetupFailure)
            .expect("setup failure recommendation")
            .clone();
        let dismissed = set_recommendation_state(
            &conn,
            &rec.recommendation_id,
            RecommendationState::Dismissed,
        )
        .unwrap()
        .expect("updated recommendation");
        assert_eq!(dismissed.state, RecommendationState::Dismissed);

        // Add a new recurrence and refresh again.
        insert_session(&conn, "s3", Some(1), "claude_code", "2026-01-03T10:00:00Z");
        insert_event(
            &conn,
            "s3",
            1,
            "2026-01-03T10:00:00Z",
            "tool",
            "tool_result",
            "bash: npm: command not found",
            Some("Bash"),
            true,
        );
        let _ = refresh_recommendations(&conn, Some(1)).unwrap();
        let after = get_recommendation(&conn, &rec.recommendation_id)
            .unwrap()
            .expect("stored recommendation");
        assert_eq!(after.state, RecommendationState::Dismissed);
        let visible = list_recommendations(&conn, Some(1), false, 100).unwrap();
        assert!(!visible
            .iter()
            .any(|r| r.recommendation_id == rec.recommendation_id));
        let all = list_recommendations(&conn, Some(1), true, 100).unwrap();
        assert!(all
            .iter()
            .any(|r| r.recommendation_id == rec.recommendation_id));
    }

    #[test]
    fn resolved_recommendation_reopens_to_regressed_on_newer_recurrence() {
        let conn = test_db();
        insert_project(&conn, 1, "repo", "C:\\repo");
        for (sid, ts) in [
            ("s1", "2026-01-01T10:00:00Z"),
            ("s2", "2026-01-02T10:00:00Z"),
        ] {
            insert_session(&conn, sid, Some(1), "claude_code", ts);
            insert_event(
                &conn,
                sid,
                1,
                ts,
                "tool",
                "tool_result",
                "ModuleNotFoundError: No module named 'requests'",
                Some("Bash"),
                true,
            );
        }
        let report = refresh_recommendations(&conn, Some(1)).unwrap();
        let rec = report
            .recommendations
            .iter()
            .find(|r| r.category == RecommendationCategory::RecurringSetupFailure)
            .expect("setup failure recommendation")
            .clone();
        set_recommendation_state(&conn, &rec.recommendation_id, RecommendationState::Resolved)
            .unwrap();
        // Force updated_at into the past so newer events are unambiguous.
        conn.execute(
            "UPDATE remediation_recommendations SET updated_at = '2026-01-02T12:00:00Z'
             WHERE recommendation_id = ?1",
            params![rec.recommendation_id],
        )
        .unwrap();

        // Refresh without newer evidence keeps resolved state.
        let _ = refresh_recommendations(&conn, Some(1)).unwrap();
        let still = get_recommendation(&conn, &rec.recommendation_id)
            .unwrap()
            .unwrap();
        assert_eq!(still.state, RecommendationState::Resolved);

        // New recurrence after updated_at reopens as regressed.
        insert_session(&conn, "s3", Some(1), "claude_code", "2026-01-03T10:00:00Z");
        insert_event(
            &conn,
            "s3",
            1,
            "2026-01-03T10:00:00Z",
            "tool",
            "tool_result",
            "ModuleNotFoundError: No module named 'requests'",
            Some("Bash"),
            true,
        );
        let _ = refresh_recommendations(&conn, Some(1)).unwrap();
        let reopened = get_recommendation(&conn, &rec.recommendation_id)
            .unwrap()
            .unwrap();
        assert_eq!(reopened.state, RecommendationState::Regressed);
        assert_eq!(reopened.recurrence_count, 2);
        assert_eq!(reopened.followup_status, Some(FollowupStatus::Regressed));
    }

    #[test]
    fn remediation_module_never_spawns_processes_or_uses_network() {
        let sources = [
            include_str!("mod.rs"),
            include_str!("schema.rs"),
            include_str!("output_budget.rs"),
            include_str!("setup_failures.rs"),
            include_str!("repeated_reads.rs"),
            include_str!("followup.rs"),
        ];
        let forbidden_tokens = [
            concat!("std::", "process"),
            concat!("Command", "::new"),
            concat!("req", "west::"),
            concat!("Tcp", "Stream"),
            concat!("std::", "net::"),
        ];
        for source in sources {
            for forbidden in forbidden_tokens {
                assert!(
                    !source.contains(forbidden),
                    "remediation must not reference {forbidden}"
                );
            }
        }
    }
}
