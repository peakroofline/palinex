use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

use crate::adapters::ParsedEvent;

pub const PROVENANCE_VERSION: &str = "1";
pub const INTENT_VERSION: &str = "1";

#[allow(dead_code)]
pub const PROVENANCE_VALUES: &[&str] = &[
    "human",
    "assistant",
    "tool_invocation",
    "tool_result",
    "system_injected",
    "continuation_summary",
    "environment_context",
    "agent_instructions",
    "subagent_prompt",
    "diff_dump",
    "empty_content",
    "duplicate_ingestion",
    "control_message",
    "unknown",
];

#[derive(Debug, Clone)]
pub struct ProvenanceInput<'a> {
    pub seq: i64,
    pub role: &'a str,
    pub event_type: &'a str,
    pub content: &'a str,
    pub timestamp: Option<&'a str>,
    pub is_error: bool,
}

#[derive(Debug, Clone)]
pub struct EventClassification {
    pub provenance: String,
    pub provenance_reason: Option<String>,
    pub content_hash: Option<String>,
    pub is_duplicate: bool,
    pub duplicate_of_seq: Option<i64>,
    pub duplicate_kind: Option<String>,
    pub interaction_intent: String,
    pub intent_confidence: f64,
    pub intent_classification: String,
    pub intent_version: String,
    pub error_source: Option<String>,
}

pub fn content_hash(content: &str) -> Option<String> {
    if content.trim().is_empty() {
        return None;
    }
    let mut hasher = Sha256::new();
    hasher.update(content.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{:02x}", byte);
    }
    Some(out)
}

fn error_source_for(
    source: &str,
    event_type: &str,
    is_error: bool,
    content: &str,
) -> Option<String> {
    if !is_error || event_type != "tool_result" {
        return None;
    }
    let value = match source {
        "claude_code" => "explicit_is_error",
        "gemini_cli" => "structured_status",
        "opencode" | "mistral_vibe" => "structured_tool_state",
        "cursor" => {
            if content.trim().is_empty() {
                "structured_status_empty_result"
            } else {
                "structured_tool_state"
            }
        }
        "antigravity" => "generic_exit_code",
        "codex_cli" => "text_pattern",
        "hermes" => "sqlite_flag",
        "pi" | "copilot_cli" | "deepseek_dsh" => "structured_flag",
        _ => "unknown",
    };
    Some(value.to_string())
}

fn looks_like_diff_dump(source: &str, content: &str) -> bool {
    let trimmed = content.trim_start();
    let lower = trimmed.to_lowercase();
    lower.starts_with("<diff-")
        || lower.starts_with("<diff ")
        || lower.starts_with("diff --git")
        || (source == "copilot_cli" && lower.contains("<diff"))
}

fn non_human_provenance(source: &str, content: &str) -> Option<(&'static str, &'static str)> {
    let lower = content.to_lowercase();
    if lower.contains("this session is being continued") {
        return Some(("continuation_summary", "continuation_marker"));
    }
    if lower.contains("<system-reminder>")
        || lower.contains("stop hook feedback")
        || lower.contains("<command-name>")
        || lower.contains("<command-message>")
        || lower.contains("<local-command")
        || lower.contains("<artifact-content-authored-by-others")
    {
        return Some(("system_injected", "system_injection_marker"));
    }
    if lower.contains("<environment_context>") {
        return Some(("environment_context", "environment_context_marker"));
    }
    if lower.contains("# agents.md instructions")
        || lower.contains("<instructions>")
        || lower.contains("agents.md instructions")
    {
        return Some(("agent_instructions", "agent_instruction_marker"));
    }
    if lower.contains("you are an explorer agent")
        || lower.contains("you are a subagent")
        || lower.contains("parent conversation id")
    {
        return Some(("subagent_prompt", "subagent_prompt_marker"));
    }
    if looks_like_diff_dump(source, content) {
        return Some(("diff_dump", "diff_marker"));
    }
    None
}

fn normalized_text(content: &str) -> String {
    content
        .trim()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn looks_like_pasted_or_code(content: &str) -> bool {
    let trimmed = content.trim();
    trimmed.contains("```")
        || trimmed.starts_with('>')
        || trimmed.contains("diff --git")
        || trimmed
            .lines()
            .any(|line| line.starts_with("    ") || line.starts_with('\t'))
}

fn classify_control(content: &str) -> Option<(&'static str, f64, &'static str)> {
    let norm = normalized_text(content);
    if norm.is_empty() {
        return None;
    }
    if norm.contains("[request interrupted by user") {
        return Some(("interruption", 0.9, "interruption_marker"));
    }
    if norm == "continue"
        || norm == "continue from where you left off"
        || norm == "continue from where you left off."
        || norm == "please continue"
        || (norm.contains("usage limit") && (norm.contains("continue") || norm.contains("resume")))
    {
        return Some(("continuation_request", 0.8, "continuation_marker"));
    }
    if [
        "yes",
        "y",
        "ok",
        "okay",
        "commit and push",
        "update?",
        "go ahead",
        "proceed",
    ]
    .contains(&norm.as_str())
    {
        return Some(("human_control", 0.7, "generic_control"));
    }
    None
}

fn classify_intent(content: &str) -> (&'static str, f64, &'static str) {
    let norm = normalized_text(content);
    if norm.is_empty() {
        return ("unknown_intent", 0.0, "empty");
    }
    if looks_like_pasted_or_code(content) || norm.len() > 500 {
        return ("human_task", 0.55, "pasted_or_long_content");
    }
    let starts = |needle: &str| norm.starts_with(needle);
    if starts("try again")
        || starts("retry")
        || starts("run it again")
        || starts("do it again")
        || starts("please try again")
    {
        return ("retry_instruction", 0.65, "short_imperative");
    }
    let correction_cues = [
        "no,",
        "no ",
        "not that",
        "that's wrong",
        "thats wrong",
        "you broke",
        "still failing",
        "doesn't work",
        "doesnt work",
        "doesnt work",
        "wrong file",
        "stop creating",
    ];
    if correction_cues.iter().any(|c| starts(c)) {
        return ("correction", 0.6, "cue_at_start");
    }
    let rejection_cues = [
        "stop",
        "don't",
        "do not",
        "reject",
        "not what i",
        "no thanks",
        "nope",
    ];
    if rejection_cues.iter().any(|c| starts(c)) {
        return ("rejection", 0.55, "cue_at_start");
    }
    let change_cues = [
        "revert",
        "undo",
        "roll back",
        "instead",
        "change ",
        "update ",
        "actually",
        "also ",
        "add ",
        "remove ",
        "rename ",
        "move ",
    ];
    if change_cues.iter().any(|c| starts(c)) || norm.contains(" instead of ") {
        return ("requirement_change", 0.45, "cue_at_start");
    }
    if norm.len() >= 20 {
        ("human_task", 0.7, "substantive_message")
    } else {
        ("unknown_intent", 0.3, "short_unclassified")
    }
}

fn classify_user_message(
    source: &str,
    content: &str,
) -> (String, Option<String>, String, f64, String, String) {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return (
            "empty_content".to_string(),
            Some("empty_or_whitespace".to_string()),
            "unknown_intent".to_string(),
            0.0,
            "inferred".to_string(),
            "empty".to_string(),
        );
    }
    if let Some((prov, reason)) = non_human_provenance(source, trimmed) {
        return (
            prov.to_string(),
            Some(reason.to_string()),
            "unknown_intent".to_string(),
            0.0,
            "inferred".to_string(),
            reason.to_string(),
        );
    }
    if let Some((intent, conf, reason)) = classify_control(trimmed) {
        return (
            "control_message".to_string(),
            Some(reason.to_string()),
            intent.to_string(),
            conf,
            "inferred".to_string(),
            reason.to_string(),
        );
    }
    let (intent, conf, reason) = classify_intent(trimmed);
    (
        "human".to_string(),
        None,
        intent.to_string(),
        conf,
        "inferred".to_string(),
        reason.to_string(),
    )
}

pub fn classify_session(
    source_name: &str,
    events: &[ProvenanceInput<'_>],
) -> Vec<EventClassification> {
    let mut out = Vec::with_capacity(events.len());
    let mut first_by_hash: HashMap<String, (i64, Option<String>, usize, String)> = HashMap::new();
    let mut last_user_hash: Option<String> = None;
    let mut last_user_idx: Option<usize> = None;

    for (idx, ev) in events.iter().enumerate() {
        let hash = content_hash(ev.content);
        let error_source = error_source_for(source_name, ev.event_type, ev.is_error, ev.content);
        if ev.role == "assistant" {
            let prov = if ev.event_type == "tool_use" {
                "tool_invocation"
            } else {
                "assistant"
            };
            out.push(EventClassification {
                provenance: prov.to_string(),
                provenance_reason: None,
                content_hash: hash,
                is_duplicate: false,
                duplicate_of_seq: None,
                duplicate_kind: None,
                interaction_intent: "not_applicable".to_string(),
                intent_confidence: 0.0,
                intent_classification: "observed".to_string(),
                intent_version: INTENT_VERSION.to_string(),
                error_source,
            });
            continue;
        }
        if ev.event_type == "tool_use" {
            out.push(EventClassification {
                provenance: "tool_invocation".to_string(),
                provenance_reason: None,
                content_hash: hash,
                is_duplicate: false,
                duplicate_of_seq: None,
                duplicate_kind: None,
                interaction_intent: "not_applicable".to_string(),
                intent_confidence: 0.0,
                intent_classification: "observed".to_string(),
                intent_version: INTENT_VERSION.to_string(),
                error_source,
            });
            continue;
        }
        if ev.role == "tool" || ev.event_type == "tool_result" {
            out.push(EventClassification {
                provenance: "tool_result".to_string(),
                provenance_reason: None,
                content_hash: hash,
                is_duplicate: false,
                duplicate_of_seq: None,
                duplicate_kind: None,
                interaction_intent: "not_applicable".to_string(),
                intent_confidence: 0.0,
                intent_classification: "observed".to_string(),
                intent_version: INTENT_VERSION.to_string(),
                error_source,
            });
            continue;
        }
        if ev.role == "system" {
            out.push(EventClassification {
                provenance: "system_injected".to_string(),
                provenance_reason: Some("system_role".to_string()),
                content_hash: hash,
                is_duplicate: false,
                duplicate_of_seq: None,
                duplicate_kind: None,
                interaction_intent: "not_applicable".to_string(),
                intent_confidence: 0.0,
                intent_classification: "observed".to_string(),
                intent_version: INTENT_VERSION.to_string(),
                error_source,
            });
            continue;
        }
        if ev.role != "user" || ev.event_type != "message" {
            out.push(EventClassification {
                provenance: "unknown".to_string(),
                provenance_reason: Some(format!("role={} type={}", ev.role, ev.event_type)),
                content_hash: hash,
                is_duplicate: false,
                duplicate_of_seq: None,
                duplicate_kind: None,
                interaction_intent: "unknown_intent".to_string(),
                intent_confidence: 0.0,
                intent_classification: "inferred".to_string(),
                intent_version: INTENT_VERSION.to_string(),
                error_source,
            });
            continue;
        }

        // User-role message: classify origin first, then duplicate dimension.
        let (base_prov, base_reason, base_intent, base_conf, base_class, base_rule) =
            classify_user_message(source_name, ev.content);
        let mut classification = EventClassification {
            provenance: base_prov,
            provenance_reason: base_reason,
            content_hash: hash.clone(),
            is_duplicate: false,
            duplicate_of_seq: None,
            duplicate_kind: None,
            interaction_intent: base_intent,
            intent_confidence: base_conf,
            intent_classification: base_class,
            intent_version: INTENT_VERSION.to_string(),
            error_source,
        };
        if classification.provenance != "empty_content" {
            if let Some(ref h) = hash {
                if let Some((first_seq, first_ts, first_idx, first_hash)) = first_by_hash.get(h) {
                    let same_ts = first_ts.is_some() && first_ts.as_deref() == ev.timestamp;
                    let adjacent = last_user_idx == Some(idx.saturating_sub(1))
                        && last_user_hash.as_deref() == Some(h.as_str());
                    let replay_source = source_name == "gemini_cli";
                    let ingestion = replay_source || same_ts || adjacent;
                    classification.is_duplicate = true;
                    classification.duplicate_of_seq = Some(*first_seq);
                    classification.duplicate_kind = Some(
                        if ingestion {
                            "ingestion"
                        } else {
                            "repeated_content"
                        }
                        .to_string(),
                    );
                    if ingestion
                        && (classification.provenance == "human"
                            || classification.provenance == "control_message")
                    {
                        classification.provenance = "duplicate_ingestion".to_string();
                        classification.provenance_reason = Some(format!(
                            "duplicate_of_seq={} first_idx={} rule={}",
                            first_seq, first_idx, base_rule
                        ));
                        classification.interaction_intent = "unknown_intent".to_string();
                        classification.intent_confidence = 0.0;
                        classification.intent_classification = "inferred".to_string();
                    } else {
                        classification.provenance_reason = Some(format!(
                            "{}; duplicate_kind={} duplicate_of_seq={}",
                            classification
                                .provenance_reason
                                .clone()
                                .unwrap_or_else(|| format!("rule={}", base_rule)),
                            classification.duplicate_kind.clone().unwrap_or_default(),
                            first_seq
                        ));
                    }
                    let _ = first_hash;
                } else {
                    first_by_hash.insert(
                        h.clone(),
                        (ev.seq, ev.timestamp.map(|s| s.to_string()), idx, h.clone()),
                    );
                }
                last_user_hash = Some(h.clone());
                last_user_idx = Some(idx);
            }
        }
        out.push(classification);
    }
    out
}

fn classify_parsed_events(source_name: &str, events: &[ParsedEvent]) -> Vec<EventClassification> {
    let inputs: Vec<ProvenanceInput<'_>> = events
        .iter()
        .map(|ev| ProvenanceInput {
            seq: ev.seq,
            role: &ev.role,
            event_type: &ev.event_type,
            content: &ev.content,
            timestamp: ev.timestamp.as_deref(),
            is_error: ev.is_error,
        })
        .collect();
    classify_session(source_name, &inputs)
}

#[derive(Debug, Default, Serialize)]
pub struct SessionInterventionMetrics {
    pub raw_user_messages: i64,
    pub human_authored_messages: i64,
    pub candidate_human_messages: i64,
    pub human_task_messages: i64,
    pub human_control_messages: i64,
    pub candidate_retries: i64,
    pub candidate_corrections: i64,
    pub candidate_requirement_changes: i64,
    pub candidate_rejections: i64,
    pub continuation_requests: i64,
    pub interruptions: i64,
    pub unknown_intent_messages: i64,
    pub empty_messages: i64,
    pub duplicate_ingestion: i64,
    pub repeated_content: i64,
    pub non_human_messages: i64,
}

fn compute_session_metrics(
    events: &[ParsedEvent],
    classifications: &[EventClassification],
) -> SessionInterventionMetrics {
    let mut m = SessionInterventionMetrics::default();
    for (ev, cls) in events.iter().zip(classifications.iter()) {
        if ev.role == "user" && ev.event_type == "message" {
            m.raw_user_messages += 1;
            match cls.provenance.as_str() {
                "empty_content" => m.empty_messages += 1,
                "duplicate_ingestion" => m.duplicate_ingestion += 1,
                "human" | "control_message" => {
                    m.human_authored_messages += 1;
                    if cls.is_duplicate {
                        if cls.duplicate_kind.as_deref() == Some("ingestion") {
                            m.duplicate_ingestion += 1;
                        } else {
                            m.repeated_content += 1;
                        }
                    } else {
                        m.candidate_human_messages += 1;
                        match cls.provenance.as_str() {
                            "control_message" => {
                                m.human_control_messages += 1;
                                match cls.interaction_intent.as_str() {
                                    "continuation_request" => m.continuation_requests += 1,
                                    "interruption" => m.interruptions += 1,
                                    _ => {}
                                }
                            }
                            _ => {
                                if cls.interaction_intent == "human_task" {
                                    m.human_task_messages += 1;
                                }
                                match cls.interaction_intent.as_str() {
                                    "retry_instruction" => m.candidate_retries += 1,
                                    "correction" => m.candidate_corrections += 1,
                                    "requirement_change" => m.candidate_requirement_changes += 1,
                                    "rejection" => m.candidate_rejections += 1,
                                    "unknown_intent" => m.unknown_intent_messages += 1,
                                    _ => {}
                                }
                            }
                        }
                    }
                }
                "system_injected"
                | "continuation_summary"
                | "environment_context"
                | "agent_instructions"
                | "subagent_prompt"
                | "diff_dump" => {
                    m.non_human_messages += 1;
                }
                _ => {
                    m.non_human_messages += 1;
                }
            }
        }
    }
    m
}

pub fn write_session_provenance(
    conn: &Connection,
    session_id: &str,
    source_name: &str,
    events: &[ParsedEvent],
    event_ids: &[i64],
) -> Result<()> {
    write_provenance_from(conn, session_id, source_name, events, event_ids, i64::MIN)
}

/// The stored events before `from`. Only user messages have their text.
fn events_before(conn: &Connection, session_id: &str, from: i64) -> Result<Vec<ParsedEvent>> {
    let mut stmt = conn.prepare_cached(
        "SELECT seq, role, event_type, timestamp,
                CASE WHEN role = 'user' AND event_type = 'message' THEN content END
         FROM events WHERE session_id = ?1 AND seq < ?2 ORDER BY seq",
    )?;
    let rows = stmt.query_map(params![session_id, from], |r| {
        let (role, kind): (String, String) = (r.get(1)?, r.get(2)?);
        let text = r.get::<_, Option<String>>(4)?.unwrap_or_default();
        let mut event = ParsedEvent::new(r.get(0)?, &role, &kind, text);
        event.timestamp = r.get(3)?;
        Ok(event)
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// `events` are the events of the session from `from` on.
pub fn write_provenance_from(
    conn: &Connection,
    session_id: &str,
    source_name: &str,
    events: &[ParsedEvent],
    event_ids: &[i64],
    from: i64,
) -> Result<()> {
    if events.is_empty() || event_ids.len() != events.len() {
        return Ok(());
    }
    // Whether a message is a repeat depends on all messages before it.
    let mut all = Vec::new();
    if from > i64::MIN {
        all = events_before(conn, session_id, from)?;
    }
    let earlier = all.len();
    let events = if earlier == 0 {
        events
    } else {
        all.extend_from_slice(events);
        &all
    };
    let classifications = classify_parsed_events(source_name, events);
    let now = Utc::now().to_rfc3339();
    // A row that would stay the same is not written again.
    let mut write = conn.prepare_cached(
        "INSERT INTO event_metadata (
                event_id, session_id, provenance, provenance_reason, content_hash,
                is_duplicate, duplicate_of_seq, duplicate_kind, interaction_intent,
                intent_confidence, intent_classification, intent_version, error_source,
                classification_version, updated_at
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)
             ON CONFLICT(event_id) DO UPDATE SET
                session_id = excluded.session_id,
                provenance = excluded.provenance,
                provenance_reason = excluded.provenance_reason,
                content_hash = excluded.content_hash,
                is_duplicate = excluded.is_duplicate,
                duplicate_of_seq = excluded.duplicate_of_seq,
                duplicate_kind = excluded.duplicate_kind,
                interaction_intent = excluded.interaction_intent,
                intent_confidence = excluded.intent_confidence,
                intent_classification = excluded.intent_classification,
                intent_version = excluded.intent_version,
                error_source = excluded.error_source,
                classification_version = excluded.classification_version,
                updated_at = excluded.updated_at
             WHERE (session_id, provenance, provenance_reason, content_hash, is_duplicate,
                    duplicate_of_seq, duplicate_kind, interaction_intent, intent_confidence,
                    intent_classification, intent_version, error_source, classification_version)
                IS NOT (excluded.session_id, excluded.provenance, excluded.provenance_reason,
                    excluded.content_hash, excluded.is_duplicate, excluded.duplicate_of_seq,
                    excluded.duplicate_kind, excluded.interaction_intent,
                    excluded.intent_confidence, excluded.intent_classification,
                    excluded.intent_version, excluded.error_source,
                    excluded.classification_version)",
    )?;
    for (event_id, cls) in event_ids.iter().zip(&classifications[earlier..]) {
        write.execute(params![
            event_id,
            session_id,
            cls.provenance,
            cls.provenance_reason,
            cls.content_hash,
            if cls.is_duplicate { 1 } else { 0 },
            cls.duplicate_of_seq,
            cls.duplicate_kind,
            cls.interaction_intent,
            cls.intent_confidence,
            cls.intent_classification,
            cls.intent_version,
            cls.error_source,
            PROVENANCE_VERSION,
            now
        ])?;
    }
    let metrics = compute_session_metrics(events, &classifications);
    upsert_session_metrics(conn, session_id, &metrics, &now)?;
    Ok(())
}

fn upsert_session_metrics(
    conn: &Connection,
    session_id: &str,
    m: &SessionInterventionMetrics,
    now: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO session_intervention_metrics (
            session_id, raw_user_messages, human_authored_messages, candidate_human_messages,
            human_task_messages, human_control_messages, candidate_retries, candidate_corrections,
            candidate_requirement_changes, candidate_rejections, continuation_requests,
            interruptions, unknown_intent_messages, empty_messages, duplicate_ingestion,
            repeated_content, non_human_messages, classification_version, updated_at
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)
         ON CONFLICT(session_id) DO UPDATE SET
            raw_user_messages = excluded.raw_user_messages,
            human_authored_messages = excluded.human_authored_messages,
            candidate_human_messages = excluded.candidate_human_messages,
            human_task_messages = excluded.human_task_messages,
            human_control_messages = excluded.human_control_messages,
            candidate_retries = excluded.candidate_retries,
            candidate_corrections = excluded.candidate_corrections,
            candidate_requirement_changes = excluded.candidate_requirement_changes,
            candidate_rejections = excluded.candidate_rejections,
            continuation_requests = excluded.continuation_requests,
            interruptions = excluded.interruptions,
            unknown_intent_messages = excluded.unknown_intent_messages,
            empty_messages = excluded.empty_messages,
            duplicate_ingestion = excluded.duplicate_ingestion,
            repeated_content = excluded.repeated_content,
            non_human_messages = excluded.non_human_messages,
            classification_version = excluded.classification_version,
            updated_at = excluded.updated_at",
        params![
            session_id,
            m.raw_user_messages,
            m.human_authored_messages,
            m.candidate_human_messages,
            m.human_task_messages,
            m.human_control_messages,
            m.candidate_retries,
            m.candidate_corrections,
            m.candidate_requirement_changes,
            m.candidate_rejections,
            m.continuation_requests,
            m.interruptions,
            m.unknown_intent_messages,
            m.empty_messages,
            m.duplicate_ingestion,
            m.repeated_content,
            m.non_human_messages,
            PROVENANCE_VERSION,
            now
        ],
    )?;
    Ok(())
}

#[derive(Debug, Default, Serialize)]
pub struct ProvenanceRecomputeSummary {
    pub sessions_scanned: usize,
    pub events_scanned: usize,
    pub metadata_written: usize,
    pub classification_version: String,
}

pub fn recompute_provenance(conn: &mut Connection) -> Result<ProvenanceRecomputeSummary> {
    let sessions: Vec<(String, String)> = {
        let mut stmt = conn.prepare("SELECT id, source_name FROM sessions ORDER BY id")?;
        let collected = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        collected
    };
    let mut summary = ProvenanceRecomputeSummary {
        classification_version: PROVENANCE_VERSION.to_string(),
        ..Default::default()
    };
    let now = Utc::now().to_rfc3339();
    type RawEventRow = (
        i64,
        i64,
        String,
        String,
        Option<String>,
        Option<String>,
        i64,
    );
    for (session_id, source_name) in sessions {
        let raw_events: Vec<RawEventRow> = {
            let mut stmt = conn.prepare(
                "SELECT id, seq, role, event_type, content, timestamp, is_error
                 FROM events WHERE session_id = ?1 ORDER BY seq ASC",
            )?;
            let collected = stmt
                .query_map(params![session_id], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            collected
        };
        if raw_events.is_empty() {
            continue;
        }
        summary.sessions_scanned += 1;
        summary.events_scanned += raw_events.len();
        let parsed: Vec<ParsedEvent> = raw_events
            .iter()
            .map(|(_, seq, role, event_type, content, timestamp, is_error)| {
                let mut ev =
                    ParsedEvent::new(*seq, role, event_type, content.clone().unwrap_or_default());
                ev.timestamp = timestamp.clone();
                ev.is_error = *is_error != 0;
                ev
            })
            .collect();
        let classifications = classify_parsed_events(&source_name, &parsed);
        let metrics = compute_session_metrics(&parsed, &classifications);
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM event_metadata WHERE session_id = ?1",
            params![session_id],
        )?;
        for ((event_id, _, _, _, _, _, _), cls) in raw_events.iter().zip(classifications.iter()) {
            tx.execute(
                "INSERT INTO event_metadata (
                    event_id, session_id, provenance, provenance_reason, content_hash,
                    is_duplicate, duplicate_of_seq, duplicate_kind, interaction_intent,
                    intent_confidence, intent_classification, intent_version, error_source,
                    classification_version, updated_at
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
                params![
                    event_id,
                    session_id,
                    cls.provenance,
                    cls.provenance_reason,
                    cls.content_hash,
                    if cls.is_duplicate { 1 } else { 0 },
                    cls.duplicate_of_seq,
                    cls.duplicate_kind,
                    cls.interaction_intent,
                    cls.intent_confidence,
                    cls.intent_classification,
                    cls.intent_version,
                    cls.error_source,
                    PROVENANCE_VERSION,
                    now
                ],
            )?;
            summary.metadata_written += 1;
        }
        upsert_session_metrics(&tx, &session_id, &metrics, &now)?;
        tx.commit()?;
    }
    Ok(summary)
}

#[derive(Debug, Serialize)]
pub struct ProvenanceCount {
    pub provenance: String,
    pub events: i64,
}

#[derive(Debug, Serialize)]
pub struct SourceProvenanceSummary {
    pub source_name: String,
    pub raw_user_messages: i64,
    pub candidate_human_messages: i64,
    pub human_task_messages: i64,
    pub human_control_messages: i64,
    pub candidate_corrections: i64,
    pub candidate_retries: i64,
    pub duplicate_ingestion: i64,
    pub repeated_content: i64,
    pub empty_messages: i64,
    pub non_human_messages: i64,
}

#[derive(Debug, Serialize)]
pub struct ProvenanceSummary {
    pub classification_version: String,
    pub intent_version: String,
    pub total_events_classified: i64,
    pub provenance_counts: Vec<ProvenanceCount>,
    pub raw_user_messages: i64,
    pub human_authored_messages: i64,
    pub candidate_human_messages: i64,
    pub human_task_messages: i64,
    pub human_control_messages: i64,
    pub candidate_retries: i64,
    pub candidate_corrections: i64,
    pub candidate_requirement_changes: i64,
    pub candidate_rejections: i64,
    pub continuation_requests: i64,
    pub interruptions: i64,
    pub unknown_intent_messages: i64,
    pub empty_messages: i64,
    pub duplicate_ingestion: i64,
    pub repeated_content: i64,
    pub non_human_messages: i64,
    pub sessions_with_candidate_human_messages: i64,
    pub sources: Vec<SourceProvenanceSummary>,
}

pub fn get_provenance_summary(conn: &Connection) -> Result<ProvenanceSummary> {
    let mut stmt = conn.prepare(
        "SELECT provenance, COUNT(*) FROM event_metadata GROUP BY provenance ORDER BY COUNT(*) DESC, provenance ASC",
    )?;
    let provenance_counts = stmt
        .query_map([], |r| {
            Ok(ProvenanceCount {
                provenance: r.get(0)?,
                events: r.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let total_events_classified: i64 =
        conn.query_row("SELECT COUNT(*) FROM event_metadata", [], |r| r.get(0))?;
    let totals = conn.query_row(
        "SELECT
            COALESCE(SUM(raw_user_messages),0),
            COALESCE(SUM(human_authored_messages),0),
            COALESCE(SUM(candidate_human_messages),0),
            COALESCE(SUM(human_task_messages),0),
            COALESCE(SUM(human_control_messages),0),
            COALESCE(SUM(candidate_retries),0),
            COALESCE(SUM(candidate_corrections),0),
            COALESCE(SUM(candidate_requirement_changes),0),
            COALESCE(SUM(candidate_rejections),0),
            COALESCE(SUM(continuation_requests),0),
            COALESCE(SUM(interruptions),0),
            COALESCE(SUM(unknown_intent_messages),0),
            COALESCE(SUM(empty_messages),0),
            COALESCE(SUM(duplicate_ingestion),0),
            COALESCE(SUM(repeated_content),0),
            COALESCE(SUM(non_human_messages),0),
            COALESCE(SUM(CASE WHEN candidate_human_messages > 0 THEN 1 ELSE 0 END),0)
         FROM session_intervention_metrics",
        [],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, i64>(8)?,
                r.get::<_, i64>(9)?,
                r.get::<_, i64>(10)?,
                r.get::<_, i64>(11)?,
                r.get::<_, i64>(12)?,
                r.get::<_, i64>(13)?,
                r.get::<_, i64>(14)?,
                r.get::<_, i64>(15)?,
                r.get::<_, i64>(16)?,
            ))
        },
    )?;
    let mut source_stmt = conn.prepare(
        "SELECT s.source_name,
                COALESCE(SUM(m.raw_user_messages),0),
                COALESCE(SUM(m.candidate_human_messages),0),
                COALESCE(SUM(m.human_task_messages),0),
                COALESCE(SUM(m.human_control_messages),0),
                COALESCE(SUM(m.candidate_corrections),0),
                COALESCE(SUM(m.candidate_retries),0),
                COALESCE(SUM(m.duplicate_ingestion),0),
                COALESCE(SUM(m.repeated_content),0),
                COALESCE(SUM(m.empty_messages),0),
                COALESCE(SUM(m.non_human_messages),0)
         FROM sessions s
         LEFT JOIN session_intervention_metrics m ON m.session_id = s.id
         GROUP BY s.source_name
         ORDER BY s.source_name",
    )?;
    let sources = source_stmt
        .query_map([], |r| {
            Ok(SourceProvenanceSummary {
                source_name: r.get(0)?,
                raw_user_messages: r.get(1)?,
                candidate_human_messages: r.get(2)?,
                human_task_messages: r.get(3)?,
                human_control_messages: r.get(4)?,
                candidate_corrections: r.get(5)?,
                candidate_retries: r.get(6)?,
                duplicate_ingestion: r.get(7)?,
                repeated_content: r.get(8)?,
                empty_messages: r.get(9)?,
                non_human_messages: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ProvenanceSummary {
        classification_version: PROVENANCE_VERSION.to_string(),
        intent_version: INTENT_VERSION.to_string(),
        total_events_classified,
        provenance_counts,
        raw_user_messages: totals.0,
        human_authored_messages: totals.1,
        candidate_human_messages: totals.2,
        human_task_messages: totals.3,
        human_control_messages: totals.4,
        candidate_retries: totals.5,
        candidate_corrections: totals.6,
        candidate_requirement_changes: totals.7,
        candidate_rejections: totals.8,
        continuation_requests: totals.9,
        interruptions: totals.10,
        unknown_intent_messages: totals.11,
        empty_messages: totals.12,
        duplicate_ingestion: totals.13,
        repeated_content: totals.14,
        non_human_messages: totals.15,
        sessions_with_candidate_human_messages: totals.16,
        sources,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::memory_db;

    fn parsed(seq: i64, role: &str, event_type: &str, content: &str) -> ParsedEvent {
        let mut ev = ParsedEvent::new(seq, role, event_type, content);
        ev.timestamp = Some("2026-07-01T10:00:00Z".to_string());
        ev
    }

    #[test]
    fn classifies_provenance_duplicates_and_filtered_interventions() {
        let events = vec![
            parsed(1, "user", "message", "Please add a parser feature"),
            parsed(2, "assistant", "message", "Sure"),
            parsed(3, "user", "message", "try again"),
            parsed(4, "user", "message", "try again"),
            parsed(
                5,
                "user",
                "message",
                "<system-reminder>Injected policy</system-reminder>",
            ),
            parsed(
                6,
                "user",
                "message",
                "This session is being continued from a previous conversation.",
            ),
            parsed(
                7,
                "user",
                "message",
                "<environment_context>repo info</environment_context>",
            ),
            parsed(8, "user", "message", "# AGENTS.md instructions\nDo things"),
            parsed(
                9,
                "user",
                "message",
                "You are an Explorer agent. Parent conversation ID: 1",
            ),
            parsed(10, "user", "message", "<diff-abc>big diff</diff-abc>"),
            parsed(11, "user", "message", "   "),
            parsed(12, "user", "message", "continue"),
            parsed(13, "user", "message", "[Request interrupted by user]"),
            parsed(14, "user", "message", "No, that's wrong, revert this"),
            parsed(
                15,
                "user",
                "message",
                "change the parser to keep raw values",
            ),
        ];
        let inputs: Vec<ProvenanceInput<'_>> = events
            .iter()
            .map(|e| ProvenanceInput {
                seq: e.seq,
                role: &e.role,
                event_type: &e.event_type,
                content: &e.content,
                timestamp: e.timestamp.as_deref(),
                is_error: e.is_error,
            })
            .collect();
        let classes = classify_session("claude_code", &inputs);
        assert_eq!(classes[0].provenance, "human");
        assert_eq!(classes[2].provenance, "human");
        assert_eq!(classes[2].interaction_intent, "retry_instruction");
        assert!(classes[3].is_duplicate);
        assert_eq!(classes[3].duplicate_kind.as_deref(), Some("ingestion"));
        assert_eq!(classes[4].provenance, "system_injected");
        assert_eq!(classes[5].provenance, "continuation_summary");
        assert_eq!(classes[6].provenance, "environment_context");
        assert_eq!(classes[7].provenance, "agent_instructions");
        assert_eq!(classes[8].provenance, "subagent_prompt");
        assert_eq!(classes[9].provenance, "diff_dump");
        assert_eq!(classes[10].provenance, "empty_content");
        assert_eq!(classes[11].provenance, "control_message");
        assert_eq!(classes[11].interaction_intent, "continuation_request");
        assert_eq!(classes[12].interaction_intent, "interruption");
        assert_eq!(classes[13].interaction_intent, "correction");
        assert_eq!(classes[14].interaction_intent, "requirement_change");

        let metrics = compute_session_metrics(&events, &classes);
        assert_eq!(metrics.raw_user_messages, 14);
        assert_eq!(metrics.candidate_human_messages, 6); // events 1, 3, 12, 13, 14, 15
        assert_eq!(metrics.human_task_messages, 1); // event 1
        assert_eq!(metrics.human_control_messages, 2);
        assert_eq!(metrics.continuation_requests, 1);
        assert_eq!(metrics.interruptions, 1);
        assert_eq!(metrics.candidate_corrections, 1);
        assert_eq!(metrics.candidate_requirement_changes, 1);
        assert_eq!(metrics.duplicate_ingestion, 1);
        assert_eq!(metrics.empty_messages, 1);
    }

    #[test]
    fn gemini_replayed_duplicates_do_not_become_corrections() {
        let events = vec![
            parsed(
                1,
                "user",
                "message",
                "no, please review this long pasted review text",
            ),
            parsed(
                2,
                "user",
                "message",
                "no, please review this long pasted review text",
            ),
            parsed(
                3,
                "user",
                "message",
                "no, please review this long pasted review text",
            ),
        ];
        let inputs: Vec<ProvenanceInput<'_>> = events
            .iter()
            .map(|e| ProvenanceInput {
                seq: e.seq,
                role: &e.role,
                event_type: &e.event_type,
                content: &e.content,
                timestamp: e.timestamp.as_deref(),
                is_error: e.is_error,
            })
            .collect();
        let classes = classify_session("gemini_cli", &inputs);
        assert_eq!(classes[1].provenance, "duplicate_ingestion");
        assert_eq!(classes[2].provenance, "duplicate_ingestion");
        let metrics = compute_session_metrics(&events, &classes);
        assert_eq!(metrics.raw_user_messages, 3);
        assert_eq!(metrics.candidate_human_messages, 1);
        assert_eq!(metrics.duplicate_ingestion, 2);
    }

    #[test]
    fn repeated_human_instruction_is_preserved_as_repeated_content() {
        let mut events = vec![parsed(1, "user", "message", "try again")];
        let mut assistant = parsed(2, "assistant", "message", "Working");
        assistant.timestamp = Some("2026-07-01T10:00:01Z".to_string());
        events.push(assistant);
        let mut second = parsed(3, "user", "message", "try again");
        second.timestamp = Some("2026-07-01T10:00:05Z".to_string());
        events.push(second);
        let inputs: Vec<ProvenanceInput<'_>> = events
            .iter()
            .map(|e| ProvenanceInput {
                seq: e.seq,
                role: &e.role,
                event_type: &e.event_type,
                content: &e.content,
                timestamp: e.timestamp.as_deref(),
                is_error: e.is_error,
            })
            .collect();
        let classes = classify_session("claude_code", &inputs);
        assert_eq!(classes[2].provenance, "human");
        assert_eq!(
            classes[2].duplicate_kind.as_deref(),
            Some("repeated_content")
        );
        let metrics = compute_session_metrics(&events, &classes);
        assert_eq!(metrics.repeated_content, 1);
        assert_eq!(metrics.candidate_human_messages, 1);
    }

    #[test]
    fn recompute_persists_metadata_and_session_metrics() {
        let mut conn = memory_db();
        conn.execute(
            "INSERT INTO sessions (id, source_name, title) VALUES ('s1','claude_code','S')",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO events (session_id,seq,role,event_type,content) VALUES ('s1',1,'user','message','Hello world')", []).unwrap();
        conn.execute("INSERT INTO events (session_id,seq,role,event_type,content) VALUES ('s1',2,'assistant','message','Hi')", []).unwrap();
        let summary = recompute_provenance(&mut conn).unwrap();
        assert_eq!(summary.sessions_scanned, 1);
        assert_eq!(summary.events_scanned, 2);
        assert_eq!(summary.metadata_written, 2);
        let prov: String = conn
            .query_row("SELECT provenance FROM event_metadata WHERE event_id = (SELECT id FROM events WHERE session_id='s1' AND seq=1)", [], |r| r.get(0))
            .unwrap();
        assert_eq!(prov, "human");
        let summary = get_provenance_summary(&conn).unwrap();
        assert_eq!(summary.raw_user_messages, 1);
        assert_eq!(summary.candidate_human_messages, 1);
    }
}
