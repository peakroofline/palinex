use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

use crate::remediation::schema::{
    push_unique, Candidate, Confidence, RecommendationCategory, RecommendationState,
};
use crate::remediation::{
    build_event_refs, candidate_id, canonical_project_id, load_session_scopes, load_tool_uses,
    observation_period, parse_ts, update_observation_bounds,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepeatedReadIntervention {
    HandoffContext,
    RepoMap,
    PersistentInstruction,
    NoAction,
}

impl RepeatedReadIntervention {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::HandoffContext => "handoff_context",
            Self::RepoMap => "repo_map",
            Self::PersistentInstruction => "persistent_instruction",
            Self::NoAction => "no_action",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepeatedReadFinding {
    pub project_id: Option<i64>,
    pub path: String,
    pub file_key: String,
    pub read_count: i64,
    pub session_count: i64,
    pub repeated_read_sessions: i64,
    pub edit_count: i64,
    pub reads_after_known_modification: i64,
    pub reads_without_observed_modification: i64,
    pub reads_confirmed_unchanged: i64,
    pub unknown_revision_state: i64,
    pub recommended_intervention: RepeatedReadIntervention,
    pub recommendation_rationale: String,
    pub evidence_refs: Vec<String>,
    pub observation_period: Option<String>,
    pub first_observed_at: Option<String>,
    pub last_observed_at: Option<String>,
}

#[derive(Clone, Copy)]
enum FileEventKind {
    Read,
    Edit,
}

struct FileEvent {
    kind: FileEventKind,
    session_id: String,
    event_id: i64,
    seq: i64,
    time: Option<DateTime<Utc>>,
    timestamp: Option<String>,
    content_hash: Option<String>,
}

struct FileAgg {
    display: String,
    events: Vec<FileEvent>,
}

fn content_hash(content: Option<&str>) -> Option<String> {
    let text = content.map(str::trim).filter(|s| !s.is_empty())?;
    Some(crate::tasks::sha256_hex(text))
}

fn is_instruction_file(path: &str) -> bool {
    let basename = path
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase();
    matches!(
        basename.as_str(),
        "agents.md"
            | "claude.md"
            | "readme.md"
            | "contributing.md"
            | "gemini.md"
            | ".cursorrules"
            | ".clinerules"
            | ".windsurfrules"
            | "copilot-instructions.md"
    )
}

/// Identify files repeatedly read across sessions and classify every read
/// honestly by observed revision evidence.
pub fn analyze_repeated_reads(
    conn: &Connection,
    project_id: Option<i64>,
) -> Result<Vec<RepeatedReadFinding>> {
    let scope_pid = match project_id {
        Some(pid) => Some(canonical_project_id(conn, pid)?),
        None => None,
    };
    let tool_uses = load_tool_uses(conn, scope_pid)?;
    if tool_uses.is_empty() {
        return Ok(Vec::new());
    }
    let sessions = load_session_scopes(conn, scope_pid)?;

    let mut files: BTreeMap<(Option<i64>, String), FileAgg> = BTreeMap::new();
    for tu in &tool_uses {
        let (Some(display), Some(file_key)) = (tu.file_display.as_deref(), tu.file_key.as_deref())
        else {
            continue;
        };
        let kind = if tu.is_read && !tu.is_error {
            FileEventKind::Read
        } else if tu.is_edit && !tu.is_error {
            FileEventKind::Edit
        } else {
            continue;
        };
        let time = tu.timestamp.as_deref().and_then(parse_ts).or_else(|| {
            sessions
                .get(&tu.session_id)
                .and_then(|s| s.started_at.as_deref())
                .and_then(parse_ts)
        });
        let entry = files
            .entry((tu.project_id, file_key.to_string()))
            .or_insert_with(|| FileAgg {
                display: display.to_string(),
                events: Vec::new(),
            });
        let hash = if matches!(kind, FileEventKind::Read) {
            content_hash(tu.result_content.as_deref())
        } else {
            None
        };
        entry.events.push(FileEvent {
            kind,
            session_id: tu.session_id.clone(),
            event_id: tu.event_id,
            seq: tu.seq,
            time,
            timestamp: tu.timestamp.clone(),
            content_hash: hash,
        });
    }

    let mut findings = Vec::new();
    for ((finding_pid, file_key), agg) in files {
        let mut events = agg.events;
        events.sort_by(|a, b| {
            let a_unknown = a.time.is_none();
            let b_unknown = b.time.is_none();
            a_unknown
                .cmp(&b_unknown)
                .then_with(|| a.time.cmp(&b.time))
                .then_with(|| a.session_id.cmp(&b.session_id))
                .then_with(|| a.seq.cmp(&b.seq))
                .then_with(|| a.event_id.cmp(&b.event_id))
        });

        let mut read_count = 0_i64;
        let mut edit_count = 0_i64;
        let mut read_sessions: BTreeSet<String> = BTreeSet::new();
        let mut read_by_session: BTreeMap<String, i64> = BTreeMap::new();
        let mut reads_after_known_modification = 0_i64;
        let mut reads_without_observed_modification = 0_i64;
        let mut reads_confirmed_unchanged = 0_i64;
        let mut unknown_revision_state = 0_i64;
        let mut edit_times: Vec<DateTime<Utc>> = Vec::new();
        let mut edit_seqs: BTreeSet<(String, i64)> = BTreeSet::new();
        let mut last_read_hash: Option<String> = None;
        let mut first_ts: Option<String> = None;
        let mut last_ts: Option<String> = None;
        let mut event_ids: Vec<i64> = Vec::new();

        for event in &events {
            update_observation_bounds(&mut first_ts, &mut last_ts, event.timestamp.as_deref());
            if event_ids.len() < 24 {
                event_ids.push(event.event_id);
            }
            match event.kind {
                FileEventKind::Edit => {
                    edit_count += 1;
                    if let Some(time) = event.time {
                        edit_times.push(time);
                    }
                    edit_seqs.insert((event.session_id.clone(), event.seq));
                    last_read_hash = None;
                }
                FileEventKind::Read => {
                    read_count += 1;
                    read_sessions.insert(event.session_id.clone());
                    *read_by_session.entry(event.session_id.clone()).or_insert(0) += 1;
                    let after_known_edit = (match event.time {
                        Some(time) => edit_times.iter().any(|edit_time| *edit_time <= time),
                        None => false,
                    }) || edit_seqs
                        .iter()
                        .any(|(sid, seq)| sid == &event.session_id && *seq < event.seq);
                    if after_known_edit {
                        reads_after_known_modification += 1;
                        last_read_hash = event.content_hash.clone();
                        continue;
                    }
                    if event.time.is_none() || event.content_hash.is_none() {
                        unknown_revision_state += 1;
                        last_read_hash = event.content_hash.clone();
                        continue;
                    }
                    let hash = event.content_hash.clone().expect("hash checked above");
                    match last_read_hash.as_deref() {
                        Some(previous) if previous == hash => {
                            reads_confirmed_unchanged += 1;
                        }
                        _ => {
                            reads_without_observed_modification += 1;
                        }
                    }
                    last_read_hash = Some(hash);
                }
            }
        }

        if read_count < 2 || read_sessions.len() < 2 {
            continue;
        }
        let repeated_read_sessions = read_by_session
            .values()
            .filter(|count| **count >= 2)
            .count() as i64;
        let is_instruction = is_instruction_file(&agg.display);
        let recommended_intervention = if reads_confirmed_unchanged >= 1
            && (reads_without_observed_modification >= 1 || reads_confirmed_unchanged >= 2)
        {
            if is_instruction {
                RepeatedReadIntervention::PersistentInstruction
            } else if reads_after_known_modification > 0 {
                RepeatedReadIntervention::HandoffContext
            } else {
                RepeatedReadIntervention::RepoMap
            }
        } else if reads_without_observed_modification >= 2
            && unknown_revision_state == 0
            && reads_after_known_modification == 0
        {
            RepeatedReadIntervention::HandoffContext
        } else {
            RepeatedReadIntervention::NoAction
        };
        let rationale = match recommended_intervention {
            RepeatedReadIntervention::RepoMap => format!(
                "Reads returned identical content across sessions without an observed modification; a compact repo map or handoff summary can describe the file's role."
            ),
            RepeatedReadIntervention::PersistentInstruction => format!(
                "Instruction-like file was read with identical content across sessions; stable guidance can live in a persistent instruction surface such as AGENTS.md."
            ),
            RepeatedReadIntervention::HandoffContext => format!(
                "Reads span multiple sessions with observed modifications or changing content; include the file's current state in handoff context instead of assuming it is unchanged."
            ),
            RepeatedReadIntervention::NoAction => format!(
                "Evidence is insufficient to classify these reads as avoidable waste (unknown revision state or routine reads after edits)."
            ),
        };

        let mut evidence_refs = build_event_refs(&event_ids, &read_sessions, 24);
        push_unique(&mut evidence_refs, format!("file:{}", agg.display));

        findings.push(RepeatedReadFinding {
            project_id: finding_pid,
            path: agg.display,
            file_key,
            read_count,
            session_count: read_sessions.len() as i64,
            repeated_read_sessions,
            edit_count,
            reads_after_known_modification,
            reads_without_observed_modification,
            reads_confirmed_unchanged,
            unknown_revision_state,
            recommended_intervention,
            recommendation_rationale: rationale,
            evidence_refs,
            observation_period: observation_period(first_ts.as_deref(), last_ts.as_deref()),
            first_observed_at: first_ts,
            last_observed_at: last_ts,
        });
    }
    Ok(findings)
}

pub(crate) fn detect_repeated_read_candidates(
    conn: &Connection,
    scope_pid: Option<i64>,
) -> Result<Vec<Candidate>> {
    let findings = analyze_repeated_reads(conn, scope_pid)?;
    let mut candidates = Vec::new();
    for finding in findings {
        if finding.recommended_intervention == RepeatedReadIntervention::NoAction {
            continue;
        }
        let scope_key = format!(
            "project={};file={}",
            finding
                .project_id
                .map(|p| p.to_string())
                .unwrap_or_else(|| "global".to_string()),
            finding.file_key
        );
        let recommendation_id =
            candidate_id(RecommendationCategory::RepeatedContextRead, &scope_key);
        let project_label = finding
            .project_id
            .map(|p| format!("project #{p}"))
            .unwrap_or_else(|| "global scope".to_string());
        let observed_impact = format!(
            "`{}` was read {} time(s) across {} session(s) ({} session(s) with repeated reads) in {}. Classification: {} read(s) after known modification, {} read(s) without observed modification, {} read(s) confirmed unchanged, {} read(s) with unknown revision state; {} edit(s) observed. Routine reads are not automatically classified as waste.",
            finding.path,
            finding.read_count,
            finding.session_count,
            finding.repeated_read_sessions,
            project_label,
            finding.reads_after_known_modification,
            finding.reads_without_observed_modification,
            finding.reads_confirmed_unchanged,
            finding.unknown_revision_state,
            finding.edit_count
        );
        let proposed_intervention = match finding.recommended_intervention {
            RepeatedReadIntervention::RepoMap => format!(
                "Add `{}` to a compact repository map or generated handoff summary so new sessions can locate its role without re-reading unchanged content. This is a suggestion only; routine reads may still be necessary.",
                finding.path
            ),
            RepeatedReadIntervention::PersistentInstruction => format!(
                "Record the stable guidance from `{}` in a persistent instruction file such as AGENTS.md so agents do not need to re-read it in every session. Review it when the file changes.",
                finding.path
            ),
            RepeatedReadIntervention::HandoffContext => format!(
                "Include `{}` and its current revision state in `palinex resume` handoff context so new sessions do not rediscover the same state. This is a suggestion only.",
                finding.path
            ),
            RepeatedReadIntervention::NoAction => continue,
        };
        let expected_tradeoffs = "A repo map, instruction, or handoff summary can become stale when the file changes; regenerate or update it after edits. No token or cost savings are claimed without follow-up measurement.".to_string();
        let verification_method = format!(
            "Apply the intervention for `{}` and compare read counts and revision-state classifications across new sessions using follow-up measurement.",
            finding.path
        );
        let confidence = if finding.reads_confirmed_unchanged >= 2 && finding.session_count >= 3 {
            Confidence::High
        } else if finding.reads_confirmed_unchanged >= 1 {
            Confidence::Medium
        } else {
            Confidence::Low
        };
        let state = if finding.reads_confirmed_unchanged >= 1 {
            RecommendationState::Actionable
        } else {
            RecommendationState::Observed
        };
        let baseline_metric = json!({
            "path": finding.path,
            "file_key": finding.file_key,
            "read_count": finding.read_count,
            "session_count": finding.session_count,
            "repeated_read_sessions": finding.repeated_read_sessions,
            "edit_count": finding.edit_count,
            "reads_after_known_modification": finding.reads_after_known_modification,
            "reads_without_observed_modification": finding.reads_without_observed_modification,
            "reads_confirmed_unchanged": finding.reads_confirmed_unchanged,
            "unknown_revision_state": finding.unknown_revision_state,
            "recommended_intervention": finding.recommended_intervention,
            "latest_observation_at": finding.last_observed_at,
        });
        candidates.push(Candidate {
            recommendation_id,
            category: RecommendationCategory::RepeatedContextRead,
            project_id: finding.project_id,
            harness_scope: None,
            model_provider_scope: None,
            problem_description: format!(
                "`{}` is repeatedly read across {} session(s) in {}.",
                finding.path, finding.session_count, project_label
            ),
            evidence_refs: finding.evidence_refs,
            eligible_population: finding.read_count,
            observation_period: finding.observation_period,
            observed_impact,
            proposed_intervention,
            config_suggestion: None,
            expected_tradeoffs,
            verification_method,
            confidence,
            state,
            baseline_metric: Some(baseline_metric),
            latest_observation_at: finding.last_observed_at,
        });
    }
    Ok(candidates)
}

/// Count reads of one file after a timestamp for follow-up measurement.
pub(crate) fn count_reads_after(
    conn: &Connection,
    project_id: Option<i64>,
    file_key: &str,
    after_ts: &str,
) -> Result<(i64, i64)> {
    let Some(after) = parse_ts(after_ts) else {
        return Ok((0, 0));
    };
    let tool_uses = load_tool_uses(conn, project_id)?;
    let mut reads = 0_i64;
    let mut sessions: BTreeSet<String> = BTreeSet::new();
    for tu in &tool_uses {
        if !tu.is_read || tu.is_error {
            continue;
        }
        if tu.file_key.as_deref() != Some(file_key) {
            continue;
        }
        let Some(ts) = tu.timestamp.as_deref().and_then(parse_ts) else {
            continue;
        };
        if ts <= after {
            continue;
        }
        reads += 1;
        sessions.insert(tu.session_id.clone());
    }
    Ok((reads, sessions.len() as i64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    use serde_json::Value;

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

    fn insert_fixture(conn: &Connection) {
        let fixture: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/remediation/repeated_reads_states.json"
        ))
        .expect("parse fixture");
        conn.execute(
            "INSERT INTO projects (id, name, root_path, created_at, updated_at)
             VALUES (1, 'repo', 'C:\\repo', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        for session in fixture["sessions"].as_array().unwrap() {
            let sid = session["id"].as_str().unwrap();
            let started = session["started_at"].as_str().unwrap();
            conn.execute(
                "INSERT INTO sessions (
                    id, source_name, project_id, primary_model, started_at, ended_at
                 ) VALUES (?1, 'claude_code', 1, 'gpt-5', ?2, ?2)",
                params![sid, started],
            )
            .unwrap();
            for ev in session["events"].as_array().unwrap() {
                conn.execute(
                    "INSERT INTO events (
                        session_id, seq, timestamp, role, event_type, content, tool_name, is_error
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    params![
                        sid,
                        ev["seq"].as_i64().unwrap(),
                        ev["timestamp"].as_str().unwrap(),
                        ev["role"].as_str().unwrap(),
                        ev["event_type"].as_str().unwrap(),
                        ev["content"].as_str().unwrap(),
                        ev["tool_name"].as_str(),
                        if ev["is_error"].as_bool().unwrap_or(false) {
                            1
                        } else {
                            0
                        }
                    ],
                )
                .unwrap();
            }
        }
    }

    #[test]
    fn repeated_reads_distinguish_after_edit_unchanged_unknown_and_drift() {
        let conn = test_db();
        insert_fixture(&conn);
        let findings = analyze_repeated_reads(&conn, Some(1)).unwrap();
        let by_path: BTreeMap<String, &RepeatedReadFinding> =
            findings.iter().map(|f| (f.path.clone(), f)).collect();

        let changed = by_path.get("src/changed.rs").expect("changed file finding");
        assert!(changed.reads_after_known_modification >= 1);
        assert_eq!(changed.edit_count, 1);

        let stable = by_path.get("src/stable.rs").expect("stable file finding");
        assert_eq!(stable.reads_confirmed_unchanged, 1);
        assert_eq!(stable.reads_without_observed_modification, 1);
        assert_eq!(
            stable.recommended_intervention,
            RepeatedReadIntervention::RepoMap
        );

        let unknown = by_path.get("src/unknown.rs").expect("unknown file finding");
        assert_eq!(unknown.unknown_revision_state, 2);
        assert_eq!(unknown.reads_confirmed_unchanged, 0);
        assert_eq!(
            unknown.recommended_intervention,
            RepeatedReadIntervention::NoAction
        );

        let drift = by_path.get("src/drift.rs").expect("drift file finding");
        assert_eq!(drift.reads_without_observed_modification, 2);
        assert_eq!(
            drift.recommended_intervention,
            RepeatedReadIntervention::HandoffContext
        );

        let instructions = by_path.get("AGENTS.md").expect("instruction file finding");
        assert_eq!(
            instructions.recommended_intervention,
            RepeatedReadIntervention::PersistentInstruction
        );
        assert!(instructions
            .recommendation_rationale
            .contains("persistent instruction"));
    }

    #[test]
    fn refresh_skips_no_action_repeated_reads() {
        let conn = test_db();
        insert_fixture(&conn);
        let report = crate::remediation::refresh_recommendations(&conn, Some(1)).unwrap();
        let repeated: Vec<_> = report
            .recommendations
            .iter()
            .filter(|r| r.category == RecommendationCategory::RepeatedContextRead)
            .collect();
        assert!(repeated
            .iter()
            .any(|r| r.problem_description.contains("src/stable.rs")));
        assert!(!repeated
            .iter()
            .any(|r| r.problem_description.contains("src/unknown.rs")));
    }
}
