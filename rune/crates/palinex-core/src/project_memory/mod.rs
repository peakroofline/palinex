#![allow(
    dead_code,
    clippy::too_many_arguments,
    clippy::useless_format,
    clippy::write_literal,
    clippy::derivable_impls,
    clippy::manual_range_contains,
    clippy::if_same_then_else,
    clippy::type_complexity,
    clippy::manual_flatten,
    clippy::needless_range_loop,
    clippy::manual_unwrap_or_default
)]

//! Durable, evidence-backed project knowledge extracted from local sessions.
//!
//! The module is deterministic and offline. It preserves complete compound
//! command recipes, separates machine-local prerequisites from shared project
//! instructions, never executes recovered commands, and keeps user
//! confirmation/rejection decisions across rescans.

mod extractor;
mod freshness;
mod instructions;
mod schema;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub use schema::{
    canonical_project_id, ensure_project_memory_tables, CommandOutcome, Confidence,
    EnvironmentScope, FreshnessState, KnowledgeKind, KnowledgeRecord, MemoryRefreshSummary,
    ProposedInstructionBlock, UserConfirmationState,
};

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};

use extractor::{
    build_resolution_candidates, command_family, extract_session, is_compatible_resolution,
    load_project_sessions, load_session_events, load_session_tc_errors, session_event_stats,
    EvidenceCandidate, FailureObs, KnowledgeCandidate, TimelineItem,
};
use freshness::apply_freshness_pass;
use schema::{
    knowledge_key_for, load_record_by_id, load_record_by_key, load_records_for_project,
    now_rfc3339, sha256_hex, EXTRACTION_VERSION,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum UpsertOutcome {
    Created,
    Updated,
    Skipped,
}

#[derive(Debug, Clone, Copy)]
struct UpsertResult {
    outcome: UpsertOutcome,
    evidence_added: bool,
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

pub fn refresh_project_memory(
    conn: &Connection,
    project_id: i64,
    project_root: Option<&std::path::Path>,
) -> Result<MemoryRefreshSummary> {
    // The handoff and the memory list both refresh when a project opens.
    static REFRESH: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one_at_a_time = REFRESH.lock().unwrap_or_else(|e| e.into_inner());

    ensure_project_memory_tables(conn)?;
    let canonical = canonical_project_id(conn, project_id)?;
    let now = now_rfc3339();
    let has_identity = crate::adapters::table_exists(conn, "project_identity")?;
    let sessions = load_project_sessions(conn, canonical, has_identity)?;
    let project_root_str = project_root
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut summary = MemoryRefreshSummary {
        project_id,
        canonical_project_id: canonical,
        sessions_scanned: 0,
        sessions_processed: 0,
        sessions_skipped: 0,
        evidence_added: 0,
        knowledge_created: 0,
        knowledge_updated: 0,
        knowledge_superseded: 0,
        knowledge_stale: 0,
        processed_at: now.clone(),
    };
    let mut pending_failures = load_pending_failures(conn, canonical)?;

    for session in sessions {
        summary.sessions_scanned += 1;
        let (event_count, last_event_id) = session_event_stats(conn, &session.id)?;
        let watermark: Option<(i64, i64, i64)> = conn
            .query_row(
                "SELECT event_count, last_event_id, extraction_version
                 FROM project_memory_watermarks
                 WHERE canonical_project_id = ?1 AND session_id = ?2",
                params![canonical, session.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((wc, wl, wv)) = watermark {
            if wc == event_count && wl == last_event_id && wv == EXTRACTION_VERSION {
                summary.sessions_skipped += 1;
                continue;
            }
        }
        if event_count == 0 {
            update_watermark(conn, canonical, &session.id, 0, 0, &now)?;
            summary.sessions_processed += 1;
            continue;
        }

        let events = load_session_events(conn, &session.id)?;
        let tc_errors = load_session_tc_errors(conn, &session.id)?;
        pending_failures.retain(|f| f.session_id != session.id);
        remove_session_evidence(conn, canonical, &session.id, &now)?;
        let extraction = extract_session(&session, &events, &tc_errors, &project_root_str);
        for candidate in &extraction.candidates {
            let res = upsert_candidate(conn, canonical, candidate, &now)?;
            apply_upsert_result(&mut summary, res);
        }
        for item in extraction.timeline {
            match item {
                TimelineItem::Failure(failure) => {
                    pending_failures.push(failure);
                }
                TimelineItem::Success(success) => {
                    if let Some(pos) = pending_failures
                        .iter()
                        .rposition(|failure| is_compatible_resolution(failure, &success))
                    {
                        let failure = pending_failures.remove(pos);
                        for candidate in build_resolution_candidates(&failure, &success) {
                            let res = upsert_candidate(conn, canonical, &candidate, &now)?;
                            apply_upsert_result(&mut summary, res);
                        }
                    }
                }
            }
        }
        update_watermark(
            conn,
            canonical,
            &session.id,
            event_count,
            last_event_id,
            &now,
        )?;
        summary.sessions_processed += 1;
    }

    let fresh = apply_freshness_pass(conn, canonical, project_root, &now)?;
    summary.knowledge_superseded += fresh.superseded;
    summary.knowledge_stale += fresh.stale;
    summary.processed_at = now;
    Ok(summary)
}

pub fn list_project_memory(
    conn: &Connection,
    project_id: i64,
    include_stale: bool,
) -> Result<Vec<KnowledgeRecord>> {
    ensure_project_memory_tables(conn)?;
    let canonical = canonical_project_id(conn, project_id)?;
    load_records_for_project(conn, canonical, include_stale)
}

pub fn search_project_memory(
    conn: &Connection,
    project_id: Option<i64>,
    query: &str,
    relevant_paths: &[String],
    limit: usize,
) -> Result<Vec<KnowledgeRecord>> {
    ensure_project_memory_tables(conn)?;
    if limit == 0 {
        return Ok(Vec::new());
    }
    let records = match project_id {
        Some(pid) => {
            let canonical = canonical_project_id(conn, pid)?;
            load_records_for_project(conn, canonical, true)?
        }
        None => {
            let mut pids: Vec<i64> = Vec::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT DISTINCT canonical_project_id FROM project_memory ORDER BY canonical_project_id ASC",
                )?;
                let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
                for row in rows {
                    pids.push(row?);
                }
            }
            let mut all = Vec::new();
            for pid in pids {
                all.extend(load_records_for_project(conn, pid, true)?);
            }
            all
        }
    };

    let query_lower = query.trim().to_lowercase();
    let query_tokens: Vec<String> = query_lower
        .split(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '\\')))
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect();
    let normalized_relevant: Vec<String> = relevant_paths
        .iter()
        .map(|p| p.trim().replace('\\', "/").to_lowercase())
        .filter(|p| !p.is_empty())
        .collect();

    let mut scored: Vec<(i64, KnowledgeRecord)> = Vec::new();
    for record in records {
        if matches!(
            record.freshness_state,
            FreshnessState::Rejected | FreshnessState::Superseded
        ) {
            continue;
        }
        let haystack = format!(
            "{} {} {}",
            record.kind.as_str(),
            record.normalized_content,
            record.display_content
        )
        .to_lowercase();
        let record_paths: Vec<String> = record
            .relevant_paths
            .iter()
            .map(|p| p.trim().replace('\\', "/").to_lowercase())
            .collect();
        let mut score = 0i64;
        if query_lower.is_empty() {
            score = 1;
        } else {
            if haystack.contains(&query_lower) {
                score += 10;
            }
            for token in &query_tokens {
                if haystack.contains(token) {
                    score += 3;
                }
            }
        }
        for wanted in &normalized_relevant {
            for actual in &record_paths {
                if actual == wanted
                    || actual.starts_with(&format!("{wanted}/"))
                    || wanted.starts_with(&format!("{actual}/"))
                    || actual.ends_with(&format!("/{wanted}"))
                {
                    score += 8;
                }
            }
        }
        if score > 0 {
            scored.push((score, record));
        }
    }
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| b.1.last_observed_at.cmp(&a.1.last_observed_at))
            .then_with(|| a.1.id.cmp(&b.1.id))
    });
    Ok(scored
        .into_iter()
        .take(limit)
        .map(|(_, record)| record)
        .collect())
}

pub fn set_memory_confirmation(
    conn: &Connection,
    memory_id: i64,
    state: UserConfirmationState,
) -> Result<Option<KnowledgeRecord>> {
    ensure_project_memory_tables(conn)?;
    let Some(existing) = load_record_by_id(conn, memory_id)? else {
        return Ok(None);
    };
    let now = now_rfc3339();
    match state {
        UserConfirmationState::Confirmed => {
            conn.execute(
                "UPDATE project_memory
                 SET user_confirmation_state = 'confirmed',
                     freshness_state = 'confirmed',
                     confidence = 'high',
                     superseded_by = NULL,
                     last_confirmed_at = ?2,
                     updated_at = ?2
                 WHERE id = ?1",
                params![memory_id, now],
            )?;
        }
        UserConfirmationState::Rejected => {
            conn.execute(
                "UPDATE project_memory
                 SET user_confirmation_state = 'rejected',
                     freshness_state = 'rejected',
                     updated_at = ?2
                 WHERE id = ?1",
                params![memory_id, now],
            )?;
        }
        UserConfirmationState::None => {
            let new_freshness = match existing.freshness_state {
                FreshnessState::Rejected => FreshnessState::Observed,
                other => other,
            };
            let new_confidence = if new_freshness == FreshnessState::Confirmed {
                existing.confidence
            } else {
                Confidence::Low
            };
            conn.execute(
                "UPDATE project_memory
                 SET user_confirmation_state = 'none',
                     freshness_state = ?2,
                     confidence = ?3,
                     updated_at = ?4
                 WHERE id = ?1",
                params![
                    memory_id,
                    new_freshness.as_str(),
                    new_confidence.as_str(),
                    now
                ],
            )?;
        }
    }
    load_record_by_id(conn, memory_id)
}

pub fn get_troubleshooting_resolutions(
    conn: &Connection,
    project_id: Option<i64>,
    query: &str,
    limit: usize,
) -> Result<Vec<KnowledgeRecord>> {
    ensure_project_memory_tables(conn)?;
    if limit == 0 {
        return Ok(Vec::new());
    }
    let records = match project_id {
        Some(pid) => {
            let canonical = canonical_project_id(conn, pid)?;
            load_records_for_project(conn, canonical, true)?
        }
        None => {
            let mut pids: Vec<i64> = Vec::new();
            {
                let mut stmt = conn.prepare(
                    "SELECT DISTINCT canonical_project_id FROM project_memory ORDER BY canonical_project_id ASC",
                )?;
                let rows = stmt.query_map([], |r| r.get::<_, i64>(0))?;
                for row in rows {
                    pids.push(row?);
                }
            }
            let mut all = Vec::new();
            for pid in pids {
                all.extend(load_records_for_project(conn, pid, true)?);
            }
            all
        }
    };
    let query_lower = query.trim().to_lowercase();
    let query_tokens: Vec<String> = query_lower
        .split_whitespace()
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect();
    let mut out: Vec<KnowledgeRecord> = Vec::new();
    for record in records {
        if record.kind != KnowledgeKind::TroubleshootingResolution {
            continue;
        }
        if record.normalized_content.starts_with("failed_approach:") {
            continue;
        }
        if matches!(
            record.freshness_state,
            FreshnessState::Rejected | FreshnessState::Superseded | FreshnessState::Stale
        ) {
            continue;
        }
        if !query_lower.is_empty() {
            let haystack =
                format!("{} {}", record.normalized_content, record.display_content).to_lowercase();
            if !haystack.contains(&query_lower)
                && !query_tokens.iter().any(|t| haystack.contains(t))
            {
                continue;
            }
        }
        out.push(record);
    }
    out.sort_by(|a, b| {
        b.evidence_count
            .cmp(&a.evidence_count)
            .then_with(|| b.last_confirmed_at.cmp(&a.last_confirmed_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    out.truncate(limit);
    Ok(out)
}

pub fn propose_project_instructions(
    conn: &Connection,
    project_id: i64,
    project_root: Option<&std::path::Path>,
) -> Result<ProposedInstructionBlock> {
    ensure_project_memory_tables(conn)?;
    instructions::build_proposed_instruction_block(conn, project_id, project_root)
}

// ---------------------------------------------------------------------------
// Storage internals
// ---------------------------------------------------------------------------

fn apply_upsert_result(summary: &mut MemoryRefreshSummary, result: UpsertResult) {
    if result.evidence_added {
        summary.evidence_added += 1;
    }
    match result.outcome {
        UpsertOutcome::Created => summary.knowledge_created += 1,
        UpsertOutcome::Updated => summary.knowledge_updated += 1,
        UpsertOutcome::Skipped => {}
    }
}

fn recompute_memory_stats(
    conn: &Connection,
    memory_id: i64,
) -> Result<(i64, i64, Option<String>, Option<String>, String)> {
    let (count, distinct, first, last): (i64, i64, Option<String>, Option<String>) = conn
        .query_row(
            "SELECT COUNT(*), COUNT(DISTINCT session_id), MIN(observed_at), MAX(observed_at)
         FROM project_memory_evidence WHERE memory_id = ?1",
            params![memory_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
    let mut stmt = conn.prepare(
        "SELECT COALESCE(session_id,''), COALESCE(event_id,0), outcome
         FROM project_memory_evidence WHERE memory_id = ?1 ORDER BY id ASC",
    )?;
    let rows = stmt.query_map(params![memory_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut parts: Vec<String> = Vec::new();
    for row in rows {
        let (sid, eid, outcome) = row?;
        parts.push(format!("{sid}|{eid}|{outcome}"));
    }
    let hash = sha256_hex(&parts.join("\n"));
    Ok((count, distinct, first, last, hash))
}

fn insert_evidence(
    conn: &Connection,
    memory_id: i64,
    evidence: &EvidenceCandidate,
    now: &str,
) -> Result<bool> {
    let observed_at = evidence
        .observed_at
        .clone()
        .unwrap_or_else(|| now.to_string());
    let changed = conn.execute(
        "INSERT OR IGNORE INTO project_memory_evidence (
            memory_id, session_id, event_id, role, observed_at, snippet, outcome, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            memory_id,
            evidence.session_id,
            evidence.event_id,
            evidence.role,
            observed_at,
            evidence.snippet,
            evidence.outcome,
            now
        ],
    )?;
    Ok(changed > 0)
}

fn trailing_failure_count(conn: &Connection, memory_id: i64) -> Result<usize> {
    let mut stmt = conn.prepare(
        "SELECT outcome FROM project_memory_evidence
         WHERE memory_id = ?1 ORDER BY id ASC",
    )?;
    let outcomes: Vec<String> = stmt
        .query_map(params![memory_id], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut trailing = 0usize;
    for outcome in outcomes.iter().rev() {
        match outcome.as_str() {
            "confirmed_failure" => trailing += 1,
            "confirmed_success" => break,
            _ => break,
        }
    }
    Ok(trailing)
}

fn upsert_candidate(
    conn: &Connection,
    canonical_project_id: i64,
    candidate: &KnowledgeCandidate,
    now: &str,
) -> Result<UpsertResult> {
    let key = knowledge_key_for(candidate.kind, &candidate.normalized_content);
    let existing = load_record_by_key(conn, canonical_project_id, &key)?;
    let is_failure = candidate.evidence.outcome == "confirmed_failure";

    let Some(existing) = existing else {
        if is_failure && !candidate.allow_unconfirmed {
            return Ok(UpsertResult {
                outcome: UpsertOutcome::Skipped,
                evidence_added: false,
            });
        }
        let paths_json = serde_json::to_string(&candidate.relevant_paths)?;
        let observed_at = candidate
            .evidence
            .observed_at
            .clone()
            .unwrap_or_else(|| now.to_string());
        let last_confirmed_at = if candidate.desired_freshness == FreshnessState::Confirmed {
            Some(observed_at.clone())
        } else {
            None
        };
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO project_memory (
                canonical_project_id, knowledge_key, kind, normalized_content,
                display_content, evidence_count, distinct_session_count, first_observed_at,
                last_observed_at, last_confirmed_at, confidence, freshness_state,
                user_confirmation_state, superseded_by, extraction_version,
                relevant_paths_json, environment_scope, evidence_hash, created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, 1, 1, ?6, ?7, ?8, ?9, ?10,
                'none', NULL, ?11, ?12, ?13, '', ?14, ?14
             )",
            params![
                canonical_project_id,
                key,
                candidate.kind.as_str(),
                candidate.normalized_content,
                candidate.display_content,
                observed_at,
                observed_at,
                last_confirmed_at,
                candidate.desired_confidence.as_str(),
                candidate.desired_freshness.as_str(),
                EXTRACTION_VERSION,
                paths_json,
                candidate.environment_scope.as_str(),
                now
            ],
        )?;
        if inserted == 0 {
            // Another process added the same record after the lookup.
            return upsert_candidate(conn, canonical_project_id, candidate, now);
        }
        let memory_id = conn.last_insert_rowid();
        let evidence_added = insert_evidence(conn, memory_id, &candidate.evidence, now)?;
        let (count, distinct, first, last, hash) = recompute_memory_stats(conn, memory_id)?;
        conn.execute(
            "UPDATE project_memory
             SET evidence_count = ?2, distinct_session_count = ?3,
                 first_observed_at = ?4, last_observed_at = ?5,
                 evidence_hash = ?6, updated_at = ?7
             WHERE id = ?1",
            params![memory_id, count, distinct, first, last, hash, now],
        )?;
        return Ok(UpsertResult {
            outcome: UpsertOutcome::Created,
            evidence_added,
        });
    };

    let evidence_added = insert_evidence(conn, existing.id, &candidate.evidence, now)?;
    let (count, distinct, first, last, hash) = recompute_memory_stats(conn, existing.id)?;

    if existing.user_confirmation_state == UserConfirmationState::Rejected {
        if evidence_added {
            conn.execute(
                "UPDATE project_memory
                 SET evidence_count = ?2, distinct_session_count = ?3,
                     first_observed_at = ?4, last_observed_at = ?5,
                     evidence_hash = ?6, freshness_state = 'rejected',
                     user_confirmation_state = 'rejected', updated_at = ?7
                 WHERE id = ?1",
                params![existing.id, count, distinct, first, last, hash, now],
            )?;
        }
        return Ok(UpsertResult {
            outcome: if evidence_added {
                UpsertOutcome::Updated
            } else {
                UpsertOutcome::Skipped
            },
            evidence_added,
        });
    }

    if existing.user_confirmation_state == UserConfirmationState::Confirmed {
        if evidence_added {
            conn.execute(
                "UPDATE project_memory
                 SET evidence_count = ?2, distinct_session_count = ?3,
                     first_observed_at = ?4, last_observed_at = ?5,
                     evidence_hash = ?6, freshness_state = 'confirmed',
                     confidence = 'high', user_confirmation_state = 'confirmed',
                     updated_at = ?7
                 WHERE id = ?1",
                params![existing.id, count, distinct, first, last, hash, now],
            )?;
        }
        return Ok(UpsertResult {
            outcome: if evidence_added {
                UpsertOutcome::Updated
            } else {
                UpsertOutcome::Skipped
            },
            evidence_added,
        });
    }

    let mut new_freshness = existing.freshness_state;
    let mut new_confidence = existing.confidence;
    let mut new_last_confirmed = existing.last_confirmed_at.clone();
    let mut new_superseded_by = existing.superseded_by.clone();

    if is_failure {
        if existing.kind.is_command_recipe() {
            let trailing = trailing_failure_count(conn, existing.id)?;
            new_freshness = if trailing >= 2 {
                FreshnessState::Stale
            } else {
                FreshnessState::Uncertain
            };
            new_confidence = Confidence::Low;
        } else if existing.kind == KnowledgeKind::TroubleshootingResolution {
            if existing.normalized_content.starts_with("failed_approach:") {
                let trailing = trailing_failure_count(conn, existing.id)?;
                new_freshness = if trailing >= 2 {
                    FreshnessState::Uncertain
                } else {
                    FreshnessState::Observed
                };
                new_confidence = Confidence::Low;
            } else {
                new_freshness = FreshnessState::Uncertain;
                new_confidence = Confidence::Low;
            }
        }
    } else if candidate.desired_freshness == FreshnessState::Confirmed {
        new_freshness = FreshnessState::Confirmed;
        new_confidence = if distinct >= 2 || count >= 2 {
            Confidence::High
        } else {
            candidate.desired_confidence
        };
        new_last_confirmed = candidate
            .evidence
            .observed_at
            .clone()
            .or_else(|| Some(now.to_string()));
        new_superseded_by = None;
    } else if matches!(
        candidate.desired_freshness,
        FreshnessState::Observed | FreshnessState::Uncertain
    ) {
        if existing.freshness_state != FreshnessState::Confirmed
            && existing.kind != KnowledgeKind::TroubleshootingResolution
        {
            new_freshness = candidate.desired_freshness;
            new_confidence = candidate.desired_confidence;
        } else if existing.kind == KnowledgeKind::TroubleshootingResolution
            && existing.normalized_content.starts_with("failed_approach:")
        {
            new_freshness = candidate.desired_freshness;
            new_confidence = candidate.desired_confidence;
        }
    }

    let display_content = if candidate.display_content.trim().is_empty() {
        existing.display_content.clone()
    } else {
        candidate.display_content.clone()
    };
    let normalized_content = if candidate.normalized_content.trim().is_empty() {
        existing.normalized_content.clone()
    } else {
        candidate.normalized_content.clone()
    };
    let mut relevant_paths = existing.relevant_paths.clone();
    for path in &candidate.relevant_paths {
        if !relevant_paths.iter().any(|p| p == path) {
            relevant_paths.push(path.clone());
        }
    }
    let paths_json = serde_json::to_string(&relevant_paths)?;
    let environment_scope = if candidate.environment_scope != EnvironmentScope::Project {
        candidate.environment_scope
    } else {
        existing.environment_scope
    };
    let changed = evidence_added
        || display_content != existing.display_content
        || normalized_content != existing.normalized_content
        || new_freshness != existing.freshness_state
        || new_confidence != existing.confidence
        || new_last_confirmed != existing.last_confirmed_at
        || new_superseded_by != existing.superseded_by
        || relevant_paths != existing.relevant_paths
        || environment_scope != existing.environment_scope;
    if changed {
        conn.execute(
            "UPDATE project_memory
             SET normalized_content = ?2, display_content = ?3,
                 evidence_count = ?4, distinct_session_count = ?5,
                 first_observed_at = ?6, last_observed_at = ?7,
                 last_confirmed_at = ?8, confidence = ?9, freshness_state = ?10,
                 superseded_by = ?11, extraction_version = ?12,
                 relevant_paths_json = ?13, environment_scope = ?14,
                 evidence_hash = ?15, updated_at = ?16
             WHERE id = ?1",
            params![
                existing.id,
                normalized_content,
                display_content,
                count,
                distinct,
                first,
                last,
                new_last_confirmed,
                new_confidence.as_str(),
                new_freshness.as_str(),
                new_superseded_by,
                EXTRACTION_VERSION,
                paths_json,
                environment_scope.as_str(),
                hash,
                now
            ],
        )?;
    }
    Ok(UpsertResult {
        outcome: if changed {
            UpsertOutcome::Updated
        } else {
            UpsertOutcome::Skipped
        },
        evidence_added,
    })
}

fn remove_session_evidence(
    conn: &Connection,
    canonical_project_id: i64,
    session_id: &str,
    now: &str,
) -> Result<usize> {
    let mut stmt = conn.prepare(
        "SELECT DISTINCT e.memory_id
         FROM project_memory_evidence e
         JOIN project_memory m ON m.id = e.memory_id
         WHERE m.canonical_project_id = ?1 AND e.session_id = ?2",
    )?;
    let ids: Vec<i64> = stmt
        .query_map(params![canonical_project_id, session_id], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if ids.is_empty() {
        return Ok(0);
    }
    let removed = conn.execute(
        "DELETE FROM project_memory_evidence
         WHERE session_id = ?1
           AND memory_id IN (SELECT id FROM project_memory WHERE canonical_project_id = ?2)",
        params![session_id, canonical_project_id],
    )?;
    for memory_id in ids {
        let Some(record) = load_record_by_id(conn, memory_id)? else {
            continue;
        };
        let (count, distinct, first, last, hash) = recompute_memory_stats(conn, memory_id)?;
        if count == 0 {
            if record.user_confirmation_state == UserConfirmationState::None {
                conn.execute(
                    "DELETE FROM project_memory WHERE id = ?1",
                    params![memory_id],
                )?;
            } else {
                let freshness =
                    if record.user_confirmation_state == UserConfirmationState::Confirmed {
                        FreshnessState::Confirmed
                    } else {
                        FreshnessState::Rejected
                    };
                conn.execute(
                    "UPDATE project_memory
                     SET evidence_count = 0, distinct_session_count = 0,
                         first_observed_at = NULL, last_observed_at = NULL,
                         evidence_hash = ?2, freshness_state = ?3, updated_at = ?4
                     WHERE id = ?1",
                    params![memory_id, hash, freshness.as_str(), now],
                )?;
            }
        } else {
            conn.execute(
                "UPDATE project_memory
                 SET evidence_count = ?2, distinct_session_count = ?3,
                     first_observed_at = ?4, last_observed_at = ?5,
                     evidence_hash = ?6, updated_at = ?7
                 WHERE id = ?1",
                params![memory_id, count, distinct, first, last, hash, now],
            )?;
        }
    }
    Ok(removed)
}

fn update_watermark(
    conn: &Connection,
    canonical_project_id: i64,
    session_id: &str,
    event_count: i64,
    last_event_id: i64,
    now: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO project_memory_watermarks (
            canonical_project_id, session_id, event_count, last_event_id,
            extraction_version, processed_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(canonical_project_id, session_id) DO UPDATE SET
            event_count = excluded.event_count,
            last_event_id = excluded.last_event_id,
            extraction_version = excluded.extraction_version,
            processed_at = excluded.processed_at",
        params![
            canonical_project_id,
            session_id,
            event_count,
            last_event_id,
            EXTRACTION_VERSION,
            now
        ],
    )?;
    Ok(())
}

fn load_pending_failures(conn: &Connection, canonical_project_id: i64) -> Result<Vec<FailureObs>> {
    let mut stmt = conn.prepare(
        "SELECT id, normalized_content, display_content, last_observed_at,
                relevant_paths_json, environment_scope
         FROM project_memory
         WHERE canonical_project_id = ?1
           AND kind = 'troubleshooting_resolution'
           AND normalized_content LIKE 'failed_approach:%'
           AND freshness_state NOT IN ('rejected', 'superseded')
         ORDER BY last_observed_at ASC, id ASC",
    )?;
    let rows = stmt.query_map(params![canonical_project_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
        ))
    })?;
    let mut out: Vec<FailureObs> = Vec::new();
    for row in rows {
        let (memory_id, normalized_content, _display_content, last_observed_at, paths_json, _scope) =
            row?;
        let rest = normalized_content
            .strip_prefix("failed_approach:")
            .unwrap_or(&normalized_content);
        let (signature_part, command_part) = rest.split_once(" => ").unwrap_or((rest, ""));
        let signature = signature_part.trim().to_string();
        if signature.is_empty() {
            continue;
        }
        let evidence: Option<(Option<String>, Option<i64>, Option<String>)> = conn
            .query_row(
                "SELECT session_id, event_id, snippet
                 FROM project_memory_evidence WHERE memory_id = ?1
                 ORDER BY id ASC LIMIT 1",
                params![memory_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((session_id, event_id, snippet)) = evidence else {
            continue;
        };
        let relevant_paths: Vec<String> = serde_json::from_str(&paths_json).unwrap_or_default();
        let command_norm = command_part.trim();
        out.push(FailureObs {
            session_id: session_id.unwrap_or_default(),
            event_id: event_id.unwrap_or(0),
            seq: 0,
            observed_at: last_observed_at,
            signature: signature.clone(),
            signature_display: signature,
            failed_family: if command_norm.is_empty() {
                None
            } else {
                command_family(command_norm)
            },
            failed_command_display: None,
            relevant_paths,
            snippet: snippet.unwrap_or_default(),
        });
    }
    Ok(out)
}
