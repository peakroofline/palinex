//! Deterministic task inventory: provenance filtering, candidate task
//! segmentation, compact evidence selection, persistence, and bounded
//! cross-session relationships.
//!
//! All content remains local. This module never calls a model and never marks
//! any task as verified.

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

pub const TASK_SEGMENTATION_VERSION: &str = "1";
pub const EVIDENCE_SELECTION_VERSION: &str = "1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceBudget {
    pub max_events: usize,
    pub max_total_chars: usize,
    pub max_human_chars: usize,
    pub max_assistant_chars: usize,
    pub max_tool_output_chars: usize,
    pub max_tool_args_chars: usize,
    pub max_error_chars: usize,
    pub max_final_statement_chars: usize,
}

impl Default for EvidenceBudget {
    fn default() -> Self {
        Self {
            max_events: 80,
            max_total_chars: 24_000,
            max_human_chars: 2_000,
            max_assistant_chars: 1_200,
            max_tool_output_chars: 1_200,
            max_tool_args_chars: 800,
            max_error_chars: 1_200,
            max_final_statement_chars: 1_500,
        }
    }
}

impl EvidenceBudget {
    pub fn from_token_budget(tokens: usize) -> Self {
        Self {
            max_total_chars: tokens.saturating_mul(4).max(2_000),
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TaskExtractionOptions {
    pub session_ids: Option<Vec<String>>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub project_id: Option<i64>,
    pub source: Option<String>,
}

#[derive(Debug, Clone)]
pub struct LoadedEvent {
    pub event_id: i64,
    pub session_id: String,
    pub seq: i64,
    pub timestamp: Option<String>,
    pub role: String,
    pub event_type: String,
    pub model: Option<String>,
    pub content: String,
    pub tool_name: Option<String>,
    pub is_error: bool,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
}

#[derive(Debug, Clone)]
#[allow(dead_code)] // telemetry columns retained for caller-side usage accounting
pub struct ClassifiedEvent {
    pub event_id: i64,
    pub session_id: String,
    pub seq: i64,
    pub timestamp: Option<String>,
    pub role: String,
    pub event_type: String,
    pub model: Option<String>,
    pub content: String,
    pub tool_name: Option<String>,
    pub is_error: bool,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub provenance: String,
    pub provenance_reason: Option<String>,
    pub content_hash: Option<String>,
    pub is_duplicate: bool,
    pub duplicate_of_seq: Option<i64>,
    pub duplicate_kind: Option<String>,
    pub interaction_intent: String,
    pub intent_confidence: f64,
    pub intent_classification: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HumanIntervention {
    pub event_id: i64,
    pub seq: i64,
    pub intervention_type: String,
    pub confidence: f64,
    pub classification: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ResolutionEvidence {
    pub final_assistant_event_id: Option<i64>,
    pub final_assistant_completion_cue: bool,
    pub final_assistant_failure_cue: bool,
    pub test_runs: i64,
    pub test_failures: i64,
    pub test_pass_after_failure_same_command: bool,
    pub final_tool_error: bool,
    pub human_acceptance_cues: Vec<i64>,
    pub human_rejection_cues: Vec<i64>,
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct VerificationReadiness {
    pub level: String,
    pub signals: Vec<String>,
    pub missing_evidence: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskEventRef {
    pub event_id: i64,
    pub seq: i64,
    pub evidence_role: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRecord {
    pub task_key: String,
    pub db_task_id: Option<i64>,
    pub session_id: String,
    pub session_ids: Vec<String>,
    pub project_id: Option<i64>,
    pub source_name: String,
    pub model_configs: Vec<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub event_start_seq: i64,
    pub event_end_seq: i64,
    pub event_count: i64,
    pub objective: String,
    pub objective_event_ids: Vec<i64>,
    pub category: String,
    pub requirements: Vec<String>,
    pub requirement_event_ids: Vec<i64>,
    pub technologies: Vec<String>,
    pub components: Vec<String>,
    pub attempt_count: i64,
    pub human_interventions: Vec<HumanIntervention>,
    pub failure_categories: Vec<String>,
    pub resolution_evidence: ResolutionEvidence,
    pub outcome_classification: String,
    pub reusability: String,
    pub verification_readiness: VerificationReadiness,
    pub confidence: f64,
    pub confidence_rationale: String,
    pub human_turns: i64,
    pub tool_calls: i64,
    pub error_count: i64,
    pub estimated_cost_usd: f64,
    pub eligible_for_semantic: bool,
    pub evidence_refs: Vec<TaskEventRef>,
    pub semantic_status: String,
    pub semantic_result: Option<serde_json::Value>,
    pub analysis_cache_key: Option<String>,
    pub related_tasks: Vec<TaskRelationship>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRelationship {
    pub from_task_key: String,
    pub to_task_key: String,
    pub relation_type: String,
    pub confidence: f64,
    pub evidence: serde_json::Value,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceItem {
    pub event_id: i64,
    pub seq: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    pub role: String,
    pub event_type: String,
    pub evidence_role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_category: Option<String>,
    pub content: String,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompactEvidence {
    pub task_key: String,
    pub evidence_selection_version: String,
    pub items: Vec<EvidenceItem>,
    pub total_chars: usize,
    pub estimated_tokens: usize,
    pub omitted_counts: BTreeMap<String, usize>,
    pub evidence_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PersistSummary {
    pub tasks_upserted: usize,
    pub task_events_written: usize,
    pub relationships_written: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TaskFilter {
    pub task_key: Option<String>,
    pub session_id: Option<String>,
    pub project_id: Option<i64>,
    pub source: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub semantic_status: Option<String>,
}

// ---------------------------------------------------------------------------
// Provenance classification (self-contained, aligned with research rules)
// ---------------------------------------------------------------------------

pub fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{:02x}", byte);
    }
    out
}

fn normalize_ws(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn is_diff_dump(source: &str, content: &str) -> bool {
    let trimmed = content.trim_start().to_ascii_lowercase();
    trimmed.starts_with("<diff-")
        || trimmed.starts_with("<diff ")
        || trimmed.starts_with("diff --git")
        || (source == "copilot_cli" && trimmed.contains("<diff"))
}

/// Text that an agent adds in the name of the user: finished background jobs,
/// loaded skills and captions of images.
pub(crate) fn is_agent_injected(content: &str) -> bool {
    let text = content.trim_start().to_ascii_lowercase();
    text.contains("<task-notification>")
        || text.starts_with("base directory for this skill:")
        || text.starts_with("[image: original")
}

fn non_human_marker(source: &str, content: &str) -> Option<(&'static str, &'static str)> {
    let lower = content.to_ascii_lowercase();
    if lower.contains("this session is being continued") {
        return Some(("continuation_summary", "continuation_marker"));
    }
    if lower.contains("<system-reminder>")
        || lower.contains("stop hook feedback")
        || lower.contains("<command-name>")
        || lower.contains("<command-message>")
        || lower.contains("<local-command")
        || lower.contains("<artifact-content-authored-by-others")
        || is_agent_injected(content)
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
        || lower.contains("you are an explorer subagent")
        || lower.contains("you are a subagent")
        || lower.contains("parent conversation id")
        || (lower.contains("your working directory is") && lower.contains("parent conversation"))
    {
        return Some(("subagent_prompt", "subagent_prompt_marker"));
    }
    if is_diff_dump(source, content) {
        return Some(("diff_dump", "diff_marker"));
    }
    None
}

fn classify_control(content: &str) -> Option<(&'static str, f64, &'static str)> {
    let norm = normalize_ws(content);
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
    let norm = normalize_ws(content);
    if norm.is_empty() {
        return ("unknown_intent", 0.0, "empty");
    }
    let pasted_or_long = norm.len() > 500
        || content.contains("```")
        || content.trim_start().starts_with('>')
        || content.contains("diff --git");
    if pasted_or_long {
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

pub fn classify_session_events(source_name: &str, events: &[LoadedEvent]) -> Vec<ClassifiedEvent> {
    let mut out = Vec::with_capacity(events.len());
    let mut first_by_hash: HashMap<String, (i64, Option<String>, usize)> = HashMap::new();
    let mut last_user_hash: Option<String> = None;
    let mut last_user_idx: Option<usize> = None;

    for (idx, ev) in events.iter().enumerate() {
        let hash = if ev.content.trim().is_empty() {
            None
        } else {
            Some(sha256_hex(&ev.content))
        };
        let mut classified = ClassifiedEvent {
            event_id: ev.event_id,
            session_id: ev.session_id.clone(),
            seq: ev.seq,
            timestamp: ev.timestamp.clone(),
            role: ev.role.clone(),
            event_type: ev.event_type.clone(),
            model: ev.model.clone(),
            content: ev.content.clone(),
            tool_name: ev.tool_name.clone(),
            is_error: ev.is_error,
            input_tokens: ev.input_tokens,
            output_tokens: ev.output_tokens,
            cache_read_tokens: ev.cache_read_tokens,
            cache_write_tokens: ev.cache_write_tokens,
            provenance: "unknown".to_string(),
            provenance_reason: None,
            content_hash: hash.clone(),
            is_duplicate: false,
            duplicate_of_seq: None,
            duplicate_kind: None,
            interaction_intent: "not_applicable".to_string(),
            intent_confidence: 0.0,
            intent_classification: "observed".to_string(),
        };

        if ev.role == "assistant" {
            classified.provenance = if ev.event_type == "tool_use" {
                "tool_invocation".to_string()
            } else {
                "assistant".to_string()
            };
            out.push(classified);
            continue;
        }
        if ev.event_type == "tool_use" {
            classified.provenance = "tool_invocation".to_string();
            out.push(classified);
            continue;
        }
        if ev.role == "tool" || ev.event_type == "tool_result" {
            classified.provenance = "tool_result".to_string();
            out.push(classified);
            continue;
        }
        if ev.role == "system" {
            classified.provenance = "system_injected".to_string();
            classified.provenance_reason = Some("system_role".to_string());
            out.push(classified);
            continue;
        }
        if ev.role != "user" || ev.event_type != "message" {
            classified.provenance = "unknown".to_string();
            classified.provenance_reason = Some(format!("role={} type={}", ev.role, ev.event_type));
            out.push(classified);
            continue;
        }

        let trimmed = ev.content.trim();
        if trimmed.is_empty() {
            classified.provenance = "empty_content".to_string();
            classified.provenance_reason = Some("empty_or_whitespace".to_string());
            classified.interaction_intent = "unknown_intent".to_string();
            classified.intent_classification = "inferred".to_string();
            out.push(classified);
            continue;
        }
        if let Some((prov, reason)) = non_human_marker(source_name, trimmed) {
            classified.provenance = prov.to_string();
            classified.provenance_reason = Some(reason.to_string());
            classified.interaction_intent = "unknown_intent".to_string();
            classified.intent_classification = "inferred".to_string();
            out.push(classified);
            continue;
        }
        if let Some((intent, conf, reason)) = classify_control(trimmed) {
            classified.provenance = "control_message".to_string();
            classified.provenance_reason = Some(reason.to_string());
            classified.interaction_intent = intent.to_string();
            classified.intent_confidence = conf;
            classified.intent_classification = "inferred".to_string();
        } else {
            let (intent, conf, reason) = classify_intent(trimmed);
            classified.provenance = "human".to_string();
            classified.provenance_reason = Some(reason.to_string());
            classified.interaction_intent = intent.to_string();
            classified.intent_confidence = conf;
            classified.intent_classification = "inferred".to_string();
        }

        if let Some(ref h) = hash {
            if let Some((first_seq, first_ts, first_idx)) = first_by_hash.get(h) {
                let same_ts = first_ts.is_some() && first_ts.as_deref() == ev.timestamp.as_deref();
                let adjacent = last_user_idx == Some(idx.saturating_sub(1))
                    && last_user_hash.as_deref() == Some(h.as_str());
                let ingestion = source_name == "gemini_cli" || same_ts || adjacent;
                classified.is_duplicate = true;
                classified.duplicate_of_seq = Some(*first_seq);
                classified.duplicate_kind = Some(
                    if ingestion {
                        "ingestion"
                    } else {
                        "repeated_content"
                    }
                    .to_string(),
                );
                if ingestion
                    && (classified.provenance == "human"
                        || classified.provenance == "control_message")
                {
                    classified.provenance = "duplicate_ingestion".to_string();
                    classified.provenance_reason = Some(format!(
                        "duplicate_of_seq={} first_idx={}",
                        first_seq, first_idx
                    ));
                    classified.interaction_intent = "unknown_intent".to_string();
                    classified.intent_confidence = 0.0;
                }
            } else {
                first_by_hash.insert(h.clone(), (ev.seq, ev.timestamp.clone(), idx));
            }
            last_user_hash = Some(h.clone());
            last_user_idx = Some(idx);
        }
        out.push(classified);
    }
    out
}

pub fn load_session_events(conn: &Connection, session_id: &str) -> Result<Vec<LoadedEvent>> {
    let mut stmt = conn.prepare(
        "SELECT id, session_id, seq, timestamp, role, event_type, model, content, tool_name,
                is_error, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens
         FROM events WHERE session_id = ?1 ORDER BY seq ASC",
    )?;
    let rows = stmt.query_map(params![session_id], |r| {
        Ok(LoadedEvent {
            event_id: r.get(0)?,
            session_id: r.get(1)?,
            seq: r.get(2)?,
            timestamp: r.get(3)?,
            role: r.get(4)?,
            event_type: r.get(5)?,
            model: r.get(6)?,
            content: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
            tool_name: r.get(8)?,
            is_error: r.get::<_, i64>(9)? != 0,
            input_tokens: r.get(10)?,
            output_tokens: r.get(11)?,
            cache_read_tokens: r.get(12)?,
            cache_write_tokens: r.get(13)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .with_context(|| format!("failed to load events for session {session_id}"))
}

pub fn load_classified_session_events(
    conn: &Connection,
    session_id: &str,
    source_name: &str,
) -> Result<Vec<ClassifiedEvent>> {
    let events = load_session_events(conn, session_id)?;
    Ok(classify_session_events(source_name, &events))
}

// ---------------------------------------------------------------------------
// Deterministic classification helpers
// ---------------------------------------------------------------------------

pub fn classify_error_content(tool_name: Option<&str>, content: &str) -> &'static str {
    let t = content.to_ascii_lowercase();
    if t.trim().is_empty() {
        return "empty_result";
    }
    if t.contains("the user doesn't want to proceed")
        || t.contains("tool use was rejected")
        || t.contains("user rejected")
        || t.contains("request interrupted")
        || t.contains("operation was aborted")
    {
        return "user_rejected_or_interrupted";
    }
    if t.contains("temporarily unavailable")
        || t.contains("safety verdict")
        || t.contains("api error")
        || t.contains("rate limit")
        || t.contains("overloaded")
    {
        return "api_or_model_unavailable";
    }
    if t.contains("command not found")
        || t.contains("not recognized as the name")
        || t.contains("is not recognized as the name")
    {
        return "command_not_found";
    }
    if t.contains("file not found")
        || t.contains("no such file or directory")
        || t.contains("enoent")
        || t.contains("cannot find the file")
        || t.contains("does not exist")
    {
        return "file_not_found";
    }
    if t.contains("permission denied")
        || t.contains("eacces")
        || t.contains("access is denied")
        || t.contains("operation not permitted")
    {
        return "permission";
    }
    if t.contains("modulenotfounderror")
        || t.contains("modulenotfound")
        || t.contains("cannot find module")
        || t.contains("importerror")
        || t.contains("no module named")
    {
        return "missing_dependency";
    }
    if t.contains("failed to resolve")
        || t.contains("version solving failed")
        || t.contains("no matching distribution")
        || t.contains("could not find a version")
        || t.contains("unable to resolve dependency")
    {
        return "dependency_resolution";
    }
    if t.contains("assertionerror")
        || t.contains("assertion failed")
        || t.contains("tests failed")
        || t.contains("failed tests")
        || t.contains("test failed")
        || t.contains("failures =")
        || t.contains("npm err! test failed")
        || t.contains(" not ok ")
    {
        return "test_failure";
    }
    if t.contains("syntaxerror")
        || t.contains("unexpected token")
        || t.contains("expected expression")
        || t.contains("cannot find name")
        || t.contains("not assignable")
        || t.contains("compile error")
        || t.contains("compilation failed")
        || t.contains("build failed")
        || t.contains("error: could not compile")
    {
        return "compile_syntax";
    }
    if t.contains("timeout")
        || t.contains("timed out")
        || t.contains("etimedout")
        || t.contains("deadline exceeded")
    {
        return "timeout";
    }
    if t.contains("connection refused")
        || t.contains("econnrefused")
        || t.contains("network error")
        || t.contains("enotfound")
        || t.contains("getaddrinfo")
        || t.contains("ssl")
        || t.contains("certificate")
        || t.contains("proxy")
    {
        return "network";
    }
    if t.contains("merge conflict") || t.contains("diverging branches") || t.contains("not a git") {
        return "git";
    }
    if (t.contains("json") && (t.contains("parse") || t.contains("decode")))
        || t.contains("unexpected end of json")
        || t.contains("invalid json")
    {
        return "json_parse";
    }
    if t.contains("string to replace not found")
        || t.contains("old_string")
        || t.contains("oldstring")
        || t.contains("no changes made")
        || t.contains("edit failed")
        || t.contains("multiple matches")
        || t.contains("matches of the string")
    {
        return "edit_mismatch";
    }
    if t.contains("javascript error")
        || t.contains("referenceerror")
        || t.contains("typeerror")
        || t.contains("uncaught")
        || t.contains("playwright")
    {
        return "browser_js";
    }
    if t.contains("traceback (most recent call last)") {
        return "runtime_exception";
    }
    if t.contains("command exited with code")
        || t.contains("exit code ")
        || t.contains("exited with code")
        || t.contains("returned non-zero")
    {
        return "nonzero_exit_unspecified";
    }
    if t.contains("error")
        || t.contains("exception")
        || t.contains("failed")
        || t.contains("failure")
    {
        return "other_error";
    }
    let _ = tool_name;
    "flagged_non_error_text"
}

pub fn is_test_command(tool_name: Option<&str>, content: &str) -> bool {
    let lower = content.to_ascii_lowercase();
    let tool = tool_name.unwrap_or("").to_ascii_lowercase();
    let shell_like = tool.contains("bash")
        || tool.contains("shell")
        || tool.contains("command")
        || tool.contains("terminal")
        || tool.contains("powershell");
    if !shell_like && !lower.contains("\"command\"") && !lower.contains("pytest") {
        // Some adapters store command text directly; still check.
    }
    let needles = [
        "pytest",
        "python -m pytest",
        "unittest",
        "py.test",
        "npm test",
        "npm run test",
        "pnpm test",
        "pnpm run test",
        "yarn test",
        "vitest",
        "jest",
        "mocha",
        "playwright test",
        "cargo test",
        "go test",
        "mvn test",
        "gradle test",
        "dotnet test",
    ];
    needles.iter().any(|n| lower.contains(n))
}

pub fn detect_technologies(text: &str) -> Vec<String> {
    let lower = text.to_ascii_lowercase();
    let pairs: &[(&str, &str)] = &[
        ("python", "Python"),
        ("pytest", "pytest"),
        ("rust", "Rust"),
        ("cargo", "Rust"),
        ("typescript", "TypeScript"),
        ("javascript", "JavaScript"),
        ("react", "React"),
        ("node", "Node.js"),
        ("java", "Java"),
        ("kotlin", "Kotlin"),
        ("golang", "Go"),
        ("go.mod", "Go"),
        ("c++", "C++"),
        ("sqlite", "SQLite"),
        ("postgres", "PostgreSQL"),
        ("mysql", "MySQL"),
        ("sql", "SQL"),
        ("docker", "Docker"),
        ("kubernetes", "Kubernetes"),
        ("pytorch", "PyTorch"),
        ("tensorflow", "TensorFlow"),
        ("pandas", "pandas"),
        ("numpy", "NumPy"),
        ("fastapi", "FastAPI"),
        ("flask", "Flask"),
        ("django", "Django"),
        ("aws", "AWS"),
        ("azure", "Azure"),
        ("gcp", "GCP"),
        ("npm", "npm"),
        ("pnpm", "pnpm"),
        ("yarn", "Yarn"),
    ];
    let mut found = BTreeSet::new();
    for (needle, label) in pairs {
        if lower.contains(needle) {
            found.insert((*label).to_string());
        }
    }
    found.into_iter().collect()
}

fn collect_json_paths(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                let kl = k.to_ascii_lowercase();
                if [
                    "path",
                    "file_path",
                    "filepath",
                    "target_file",
                    "targetfile",
                    "file",
                    "filename",
                    "component",
                    "module",
                ]
                .contains(&kl.as_str())
                {
                    if let Some(s) = v.as_str() {
                        out.push(s.to_string());
                    }
                }
                collect_json_paths(v, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_json_paths(item, out);
            }
        }
        _ => {}
    }
}

pub fn extract_file_components(tool_name: Option<&str>, content: &str) -> Vec<String> {
    let mut raw = Vec::new();
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(content) {
        collect_json_paths(&v, &mut raw);
    }
    // Also scan tokens for path-like strings (works for non-JSON shell args).
    for token in content.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '`' | '<' | '>' | '(' | ')' | '[' | ']' | '{' | '}' | ',' | ';'
            )
    }) {
        let t = token.trim();
        if t.len() < 3 || t.len() > 260 {
            continue;
        }
        let has_sep = t.contains('/') || t.contains('\\');
        let has_ext = t
            .rsplit('.')
            .next()
            .map(|e| !e.is_empty() && e.len() <= 8)
            .unwrap_or(false);
        if (has_sep || has_ext)
            && !t.starts_with("http")
            && !t.starts_with("-")
            && !t.contains("://")
            && !t.chars().all(|c| c.is_ascii_digit())
        {
            raw.push(t.to_string());
        }
    }
    let tool = tool_name.unwrap_or("").to_ascii_lowercase();
    let read_like = tool.contains("read")
        || tool.contains("edit")
        || tool.contains("write")
        || tool.contains("view")
        || tool.contains("patch")
        || tool.contains("replace");
    let mut out = BTreeSet::new();
    for p in raw {
        let normalized = p.replace('\\', "/");
        let trimmed = normalized.trim().trim_end_matches(['.', ',', ';', ':']);
        if trimmed.is_empty() || trimmed.len() > 240 {
            continue;
        }
        if !read_like && !trimmed.contains('/') && !trimmed.contains('.') {
            continue;
        }
        out.insert(trimmed.to_string());
    }
    out.into_iter().take(80).collect()
}

fn parse_ts_seconds(ts: &str) -> Option<i64> {
    let s = ts.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.timestamp());
    }
    if let Ok(v) = s.parse::<f64>() {
        return Some(v as i64);
    }
    None
}

fn new_objective_cue(text: &str, intent: &str, gap_secs: Option<i64>) -> bool {
    if gap_secs.map(|g| g > 3600).unwrap_or(false) {
        return true;
    }
    if [
        "retry_instruction",
        "correction",
        "rejection",
        "requirement_change",
        "continuation_request",
        "interruption",
        "human_control",
    ]
    .contains(&intent)
    {
        return false;
    }
    let trimmed = text.trim();
    if trimmed.len() < 15 {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    let starts = |prefix: &str| lower.starts_with(prefix);
    let new_prefixes = [
        "now ",
        "next ",
        "new task",
        "another ",
        "separate ",
        "switch to",
        "can you",
        "could you",
        "please",
        "i want",
        "i need",
        "build ",
        "create ",
        "implement ",
        "fix ",
        "add ",
        "write ",
        "refactor ",
        "investigate ",
        "analyze ",
        "research ",
        "design ",
        "migrate ",
        "deploy ",
        "setup ",
        "set up ",
        "configure ",
        "update ",
        "change ",
        "remove ",
        "delete ",
        "rename ",
        "move ",
        "check ",
        "find ",
        "look at ",
        "explain ",
        "review ",
        "test ",
        "run ",
    ];
    if !new_prefixes.iter().any(|p| starts(p)) {
        return false;
    }
    let head = utf8_prefix(&lower, 140);
    let references_previous = [
        "still", "again", "instead", "that", "this", "it ", "you", "your", "why", "what", "how",
        "continue", "same", "revert", "wrong", "no,", "doesn't", "doesnt", "failed", "error",
        "issue", "bug",
    ]
    .iter()
    .any(|cue| head.contains(cue));
    !references_previous
}

fn utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn utf8_suffix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut start = s.len().saturating_sub(max_bytes);
    while start < s.len() && !s.is_char_boundary(start) {
        start += 1;
    }
    &s[start..]
}

fn content_cues_completion(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let tail = utf8_suffix(&lower, 500);
    [
        "done",
        "completed",
        "finished",
        "all set",
        "implemented",
        "tests pass",
        "passing",
        "success",
        "fixed",
        "resolved",
        "ready",
    ]
    .iter()
    .any(|c| tail.contains(c))
}

fn content_cues_failure(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let tail = utf8_suffix(&lower, 500);
    [
        "failed",
        "cannot",
        "can't",
        "unable",
        "error",
        "still",
        "next step",
        "need to",
        "todo",
        "not working",
        "blocked",
    ]
    .iter()
    .any(|c| tail.contains(c))
}

fn text_cues_acceptance(text: &str) -> bool {
    let lower = text.trim().to_ascii_lowercase();
    [
        "looks good",
        "works",
        "perfect",
        "thanks",
        "great",
        "that's it",
        "exactly",
        "yes, that",
    ]
    .iter()
    .any(|c| lower.contains(c))
}

fn objective_keywords(objective: &str) -> HashSet<String> {
    let stop: HashSet<&str> = [
        "the",
        "and",
        "for",
        "with",
        "this",
        "that",
        "from",
        "into",
        "have",
        "need",
        "want",
        "please",
        "make",
        "using",
        "use",
        "add",
        "fix",
        "create",
        "update",
        "change",
        "file",
        "code",
        "project",
        "repo",
        "repository",
        "session",
        "task",
        "run",
        "test",
        "tests",
        "should",
        "would",
        "could",
        "when",
        "what",
        "where",
        "which",
        "there",
        "their",
        "then",
        "than",
        "also",
        "just",
        "like",
        "only",
        "some",
        "more",
        "most",
        "all",
        "any",
        "can",
    ]
    .into_iter()
    .collect();
    objective
        .to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|w| w.len() >= 3 && !stop.contains(*w))
        .map(|w| w.to_string())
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

fn truncate_chars(s: &str, max_chars: usize) -> (String, bool) {
    if s.chars().count() <= max_chars {
        return (s.to_string(), false);
    }
    let truncated: String = s.chars().take(max_chars).collect();
    (format!("{}…[truncated]", truncated), true)
}

// ---------------------------------------------------------------------------
// Task extraction
// ---------------------------------------------------------------------------

struct SessionRow {
    id: String,
    source_name: String,
    project_id: Option<i64>,
    title: Option<String>,
    primary_model: Option<String>,
    started_at: Option<String>,
    ended_at: Option<String>,
    estimated_cost_usd: f64,
    primary_language: Option<String>,
}

fn load_sessions(conn: &Connection, opts: &TaskExtractionOptions) -> Result<Vec<SessionRow>> {
    let mut sql = String::from(
        "SELECT s.id, s.source_name, s.project_id, s.title, s.primary_model, s.started_at,
                s.ended_at, s.estimated_cost_usd, p.primary_language
         FROM sessions s LEFT JOIN projects p ON p.id = s.project_id WHERE 1=1",
    );
    let mut args: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(ids) = &opts.session_ids {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        sql.push_str(" AND s.id IN (");
        for (i, id) in ids.iter().enumerate() {
            if i > 0 {
                sql.push(',');
            }
            sql.push_str(&format!("?{}", args.len() + 1));
            args.push(rusqlite::types::Value::Text(id.clone()));
        }
        sql.push(')');
    }
    if let Some(from) = &opts.from {
        sql.push_str(&format!(
            " AND substr(COALESCE(s.started_at,''),1,10) >= ?{}",
            args.len() + 1
        ));
        args.push(rusqlite::types::Value::Text(from.clone()));
    }
    if let Some(to) = &opts.to {
        sql.push_str(&format!(
            " AND substr(COALESCE(s.started_at,''),1,10) <= ?{}",
            args.len() + 1
        ));
        args.push(rusqlite::types::Value::Text(to.clone()));
    }
    if let Some(project_id) = opts.project_id {
        sql.push_str(&format!(" AND s.project_id = ?{}", args.len() + 1));
        args.push(rusqlite::types::Value::Integer(project_id));
    }
    if let Some(source) = &opts.source {
        sql.push_str(&format!(" AND s.source_name = ?{}", args.len() + 1));
        args.push(rusqlite::types::Value::Text(source.clone()));
    }
    sql.push_str(" ORDER BY s.started_at ASC, s.id ASC");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), |r| {
        Ok(SessionRow {
            id: r.get(0)?,
            source_name: r.get(1)?,
            project_id: r.get(2)?,
            title: r.get(3)?,
            primary_model: r.get(4)?,
            started_at: r.get(5)?,
            ended_at: r.get(6)?,
            estimated_cost_usd: r.get(7)?,
            primary_language: r.get(8)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .context("failed to load sessions for task extraction")
}

#[allow(clippy::too_many_arguments)]
fn build_task_record(
    session: &SessionRow,
    seg_events: &[ClassifiedEvent],
    all_event_count: usize,
    objective_event: Option<&ClassifiedEvent>,
    fallback_objective: &str,
    start_seq: i64,
    end_seq: i64,
    default_budget: &EvidenceBudget,
) -> TaskRecord {
    let first_event = seg_events.first();
    let last_event = seg_events.last();
    let started_at = first_event
        .and_then(|e| e.timestamp.clone())
        .or_else(|| session.started_at.clone());
    let ended_at = last_event
        .and_then(|e| e.timestamp.clone())
        .or_else(|| session.ended_at.clone());

    let human_events: Vec<&ClassifiedEvent> = seg_events
        .iter()
        .filter(|e| e.provenance == "human" && !e.is_duplicate && !e.content.trim().is_empty())
        .collect();
    let objective = objective_event
        .map(|e| e.content.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback_objective.trim().to_string());
    let objective_event_ids: Vec<i64> = objective_event
        .map(|e| vec![e.event_id])
        .unwrap_or_default();
    let human_turns = human_events.len() as i64;

    let mut requirements = Vec::new();
    let mut requirement_event_ids = Vec::new();
    let mut interventions = Vec::new();
    let first_human_event_id = objective_event.map(|e| e.event_id);
    for ev in seg_events {
        let is_human_or_control = ev.provenance == "human" || ev.provenance == "control_message";
        if !is_human_or_control || ev.is_duplicate || ev.content.trim().is_empty() {
            continue;
        }
        let is_first = Some(ev.event_id) == first_human_event_id;
        let intent = ev.interaction_intent.as_str();
        if !is_first
            && ev.provenance == "human"
            && matches!(
                intent,
                "human_task" | "requirement_change" | "unknown_intent"
            )
        {
            requirements.push(ev.content.trim().chars().take(1000).collect::<String>());
            requirement_event_ids.push(ev.event_id);
        }
        if ev.provenance == "control_message"
            || matches!(
                intent,
                "retry_instruction"
                    | "correction"
                    | "rejection"
                    | "requirement_change"
                    | "interruption"
                    | "continuation_request"
                    | "human_control"
            )
        {
            interventions.push(HumanIntervention {
                event_id: ev.event_id,
                seq: ev.seq,
                intervention_type: intent.to_string(),
                confidence: ev.intent_confidence,
                classification: ev.intent_classification.clone(),
                text: ev.content.trim().chars().take(600).collect(),
            });
        }
    }

    let all_text = seg_events
        .iter()
        .map(|e| e.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let mut technologies = detect_technologies(&all_text);
    if let Some(lang) = &session.primary_language {
        let label = match lang.as_str() {
            "Rust" => Some("Rust"),
            "Python" => Some("Python"),
            "TypeScript/JS" => Some("TypeScript"),
            "Java" => Some("Java"),
            "Java/Kotlin" => Some("Java"),
            "Go" => Some("Go"),
            _ => None,
        };
        if let Some(label) = label {
            if !technologies.iter().any(|t| t == label) {
                technologies.push(label.to_string());
                technologies.sort();
            }
        }
    }

    let mut components = BTreeSet::new();
    let mut tool_calls = 0i64;
    let mut error_count = 0i64;
    let mut failure_categories = BTreeSet::new();
    let mut model_set = BTreeSet::new();
    if let Some(m) = &session.primary_model {
        if !m.trim().is_empty() && m != "unknown" && m != "default" {
            model_set.insert(m.clone());
        }
    }
    let mut attempt_count = 0i64;
    for ev in seg_events {
        if let Some(m) = &ev.model {
            if !m.trim().is_empty() && m != "unknown" && m != "default" {
                model_set.insert(m.clone());
            }
        }
        if ev.event_type == "tool_use" {
            tool_calls += 1;
            for c in extract_file_components(ev.tool_name.as_deref(), &ev.content) {
                components.insert(c);
            }
        }
        if ev.role == "assistant" && ev.event_type == "message" {
            attempt_count += 1;
        }
        if ev.is_error {
            error_count += 1;
            failure_categories
                .insert(classify_error_content(ev.tool_name.as_deref(), &ev.content).to_string());
        }
    }
    if attempt_count == 0 {
        attempt_count = 1;
    }

    // Test evidence and resolution evidence using FIFO tool-use pairing.
    let mut resolution = ResolutionEvidence::default();
    let mut pending_tool_tests: Vec<Option<String>> = Vec::new();
    let mut seen_test_failures: HashMap<String, bool> = HashMap::new();
    for ev in seg_events {
        if ev.event_type == "tool_use" {
            let is_test = is_test_command(ev.tool_name.as_deref(), &ev.content);
            if is_test {
                resolution.test_runs += 1;
                pending_tool_tests.push(Some(normalize_ws(&ev.content)));
            } else {
                pending_tool_tests.push(None);
            }
        } else if ev.event_type == "tool_result" && !pending_tool_tests.is_empty() {
            let maybe_test = pending_tool_tests.remove(0);
            if let Some(norm) = maybe_test {
                if ev.is_error {
                    resolution.test_failures += 1;
                    seen_test_failures.insert(norm, true);
                } else if seen_test_failures.get(&norm).copied().unwrap_or(false) {
                    resolution.test_pass_after_failure_same_command = true;
                }
            }
        }
    }
    if let Some(last) = seg_events.last() {
        resolution.final_tool_error = last.is_error;
    }
    let final_assistant = seg_events
        .iter()
        .rev()
        .find(|e| e.role == "assistant" && e.event_type == "message");
    if let Some(ev) = final_assistant {
        resolution.final_assistant_event_id = Some(ev.event_id);
        resolution.final_assistant_completion_cue = content_cues_completion(&ev.content);
        resolution.final_assistant_failure_cue = content_cues_failure(&ev.content);
    }
    for ev in &human_events {
        if text_cues_acceptance(&ev.content) {
            resolution.human_acceptance_cues.push(ev.event_id);
        }
        if matches!(ev.interaction_intent.as_str(), "rejection" | "correction")
            || ev.content.to_ascii_lowercase().contains("wrong")
        {
            resolution.human_rejection_cues.push(ev.event_id);
        }
    }
    resolution.notes.push(
        "Final assistant claims are not independent verification; verified outcomes require separate execution or explicit evidence validation.".to_string(),
    );

    let outcome_classification =
        if resolution.final_assistant_failure_cue || resolution.final_tool_error {
            "claimed_unresolved".to_string()
        } else if resolution.test_pass_after_failure_same_command
            || (resolution.final_assistant_completion_cue && resolution.test_runs > 0)
        {
            "partial".to_string()
        } else if resolution.final_assistant_completion_cue {
            "claimed_resolved".to_string()
        } else {
            "inconclusive".to_string()
        };

    let mut readiness_signals = Vec::new();
    let mut missing_evidence = Vec::new();
    if resolution.test_runs > 0 {
        readiness_signals.push(format!("{} test command run(s)", resolution.test_runs));
    }
    if resolution.test_failures > 0 {
        readiness_signals.push(format!("{} failing test run(s)", resolution.test_failures));
    }
    if resolution.test_pass_after_failure_same_command {
        readiness_signals.push("same-command test pass observed after failure".to_string());
    }
    if !components.is_empty() {
        readiness_signals.push(format!("{} component/file identifier(s)", components.len()));
    }
    if human_turns > 0 {
        readiness_signals.push(format!("{} candidate human message(s)", human_turns));
    }
    if session.project_id.is_none() {
        missing_evidence.push("missing_project_link".to_string());
    }
    if resolution.test_runs == 0 {
        missing_evidence.push("no_test_evidence".to_string());
    }
    if components.is_empty() {
        missing_evidence.push("no_repository_components_extracted".to_string());
    }
    missing_evidence.push("base_commit_and_workspace_state_unavailable".to_string());
    missing_evidence.push("independent_verification_required".to_string());
    let readiness_level = if resolution.test_runs > 0
        && resolution.test_failures > 0
        && resolution.test_pass_after_failure_same_command
        && session.project_id.is_some()
    {
        "candidate_high"
    } else if resolution.test_runs > 0 && session.project_id.is_some() {
        "candidate_medium"
    } else if !components.is_empty() || resolution.test_runs > 0 {
        "low"
    } else {
        "insufficient"
    };

    let reusability = if objective.len() >= 20
        && human_turns >= 1
        && (resolution.test_runs > 0 || components.len() >= 2)
    {
        "high"
    } else if objective.len() >= 20 && (resolution.test_runs > 0 || !components.is_empty()) {
        "medium"
    } else if human_turns >= 1 {
        "low"
    } else {
        "unknown"
    };

    let mut confidence = 0.25_f64;
    let mut rationale_parts = Vec::new();
    if human_turns >= 1 {
        confidence += 0.2;
        rationale_parts.push("candidate human request present");
    }
    if objective.chars().count() >= 20 {
        confidence += 0.1;
        rationale_parts.push("substantive objective text");
    }
    if seg_events.len() >= 3 {
        confidence += 0.1;
        rationale_parts.push("multiple events in task range");
    }
    if !components.is_empty() {
        confidence += 0.05;
        rationale_parts.push("file/components extracted");
    }
    if resolution.test_runs > 0 {
        confidence += 0.1;
        rationale_parts.push("test command evidence present");
    }
    if session.project_id.is_some() {
        confidence += 0.05;
        rationale_parts.push("linked project");
    }
    confidence = confidence.min(0.9);
    let confidence_rationale = if rationale_parts.is_empty() {
        "Heuristic segmentation with no human request evidence.".to_string()
    } else {
        format!("Heuristic task extraction: {}.", rationale_parts.join(", "))
    };

    let estimated_cost_usd = if all_event_count > 0 {
        session.estimated_cost_usd * (seg_events.len() as f64 / all_event_count as f64)
    } else {
        0.0
    };

    let key_basis = format!(
        "{}|{}|{}|{}",
        session.id,
        start_seq,
        objective_event.map(|e| e.seq).unwrap_or(0),
        objective
    );
    let task_key = format!("t_{}", &sha256_hex(&key_basis)[..16]);
    let eligible_for_semantic = human_turns >= 1 && !objective.trim().is_empty();

    let mut task = TaskRecord {
        task_key,
        db_task_id: None,
        session_id: session.id.clone(),
        session_ids: vec![session.id.clone()],
        project_id: session.project_id,
        source_name: session.source_name.clone(),
        model_configs: model_set.into_iter().collect(),
        started_at,
        ended_at,
        event_start_seq: start_seq,
        event_end_seq: end_seq,
        event_count: seg_events.len() as i64,
        objective,
        objective_event_ids,
        category: "other".to_string(),
        requirements,
        requirement_event_ids,
        technologies,
        components: components.into_iter().collect(),
        attempt_count,
        human_interventions: interventions,
        failure_categories: failure_categories.into_iter().collect(),
        resolution_evidence: resolution,
        outcome_classification,
        reusability: reusability.to_string(),
        verification_readiness: VerificationReadiness {
            level: readiness_level.to_string(),
            signals: readiness_signals,
            missing_evidence,
        },
        confidence,
        confidence_rationale,
        human_turns,
        tool_calls,
        error_count,
        estimated_cost_usd,
        eligible_for_semantic,
        evidence_refs: Vec::new(),
        semantic_status: "unanalyzed".to_string(),
        semantic_result: None,
        analysis_cache_key: None,
        related_tasks: Vec::new(),
    };
    // Deterministic category heuristic (validated as heuristic in research).
    task.category = deterministic_category(&task);
    let evidence = select_compact_evidence(&task, seg_events, default_budget);
    task.evidence_refs = evidence
        .items
        .iter()
        .map(|item| TaskEventRef {
            event_id: item.event_id,
            seq: item.seq,
            evidence_role: item.evidence_role.clone(),
        })
        .collect();
    task
}

fn deterministic_category(task: &TaskRecord) -> String {
    let mut text = task.objective.to_ascii_lowercase();
    for r in &task.requirements {
        text.push(' ');
        text.push_str(&r.to_ascii_lowercase());
    }
    let count = |needles: &[&str]| needles.iter().filter(|n| text.contains(**n)).count();
    let scores = [
        (
            "ml_experimentation_data",
            count(&[
                "experiment",
                "training",
                "dataset",
                "eval",
                "benchmark",
                "kaggle",
                "wandb",
                "notebook",
                "pandas",
                "numpy",
                "pytorch",
                "torch",
                "hyperparameter",
                "metric",
                "paper",
                "thesis",
                "plot",
                "figure",
                "baseline",
                "ablation",
                "model",
            ]),
        ),
        (
            "bug_fix_debug",
            count(&[
                "fix",
                "debug",
                "bug",
                "crash",
                "broken",
                "not working",
                "doesn't work",
                "doesnt work",
                "traceback",
                "exception",
                "revert",
            ]),
        ),
        (
            "feature_dev",
            count(&[
                "add",
                "implement",
                "build",
                "create",
                "feature",
                "support",
                "integrate",
                "endpoint",
                "component",
                "page",
                "api",
                "function",
                "script",
                "package",
                "app",
            ]),
        ),
        (
            "refactor",
            count(&[
                "refactor",
                "clean up",
                "cleanup",
                "restructure",
                "rename",
                "simplify",
                "organize",
                "modular",
                "monolith",
            ]),
        ),
        (
            "testing",
            count(&["write tests", "unit test", "pytest", "coverage", "ci"]),
        ),
        (
            "documentation",
            count(&["readme", "documentation", "docs", "docstring", "guide"]),
        ),
        (
            "repo_understanding_research",
            count(&[
                "explain",
                "how does",
                "where is",
                "investigate",
                "review",
                "understand",
                "audit",
                "summarize",
                "research",
                "compare",
                "analyze",
                "inspect",
            ]),
        ),
        (
            "env_setup_config_deps",
            count(&[
                "install",
                "setup",
                "set up",
                "configure",
                "venv",
                "environment",
                "dependency",
                "dependencies",
                "docker",
                "deploy",
                "migrate",
                "migration",
                "database",
            ]),
        ),
        (
            "architecture_planning",
            count(&[
                "plan",
                "design",
                "architecture",
                "architect",
                "approach",
                "strategy",
                "roadmap",
                "spec",
            ]),
        ),
    ];
    let best = scores.iter().map(|(_, n)| *n).max().unwrap_or(0);
    if best == 0 {
        return "other".to_string();
    }
    let priority = [
        "bug_fix_debug",
        "feature_dev",
        "ml_experimentation_data",
        "env_setup_config_deps",
        "refactor",
        "testing",
        "architecture_planning",
        "documentation",
        "repo_understanding_research",
    ];
    for p in priority {
        if scores.iter().any(|(name, n)| *name == p && *n == best) {
            return p.to_string();
        }
    }
    "other".to_string()
}

pub fn extract_tasks(conn: &Connection, opts: &TaskExtractionOptions) -> Result<Vec<TaskRecord>> {
    let sessions = load_sessions(conn, opts)?;
    let budget = EvidenceBudget::default();
    let mut tasks = Vec::new();
    for session in sessions {
        let events = load_session_events(conn, &session.id)?;
        if events.is_empty() {
            continue;
        }
        let classified = classify_session_events(&session.source_name, &events);
        let total = classified.len();
        let human_positions: Vec<usize> = classified
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                e.provenance == "human" && !e.is_duplicate && !e.content.trim().is_empty()
            })
            .map(|(i, _)| i)
            .collect();
        if human_positions.is_empty() {
            let start_seq = classified.first().map(|e| e.seq).unwrap_or(1);
            let end_seq = classified.last().map(|e| e.seq).unwrap_or(start_seq);
            let fallback = session
                .title
                .clone()
                .filter(|t| !t.trim().is_empty())
                .unwrap_or_else(|| format!("Session {}", session.id));
            let mut task = build_task_record(
                &session,
                &classified,
                total,
                None,
                &fallback,
                start_seq,
                end_seq,
                &budget,
            );
            task.eligible_for_semantic = false;
            task.confidence = task.confidence.min(0.2);
            task.confidence_rationale =
                "No candidate human request found; session-level placeholder only.".to_string();
            tasks.push(task);
            continue;
        }

        let mut boundaries: Vec<usize> = vec![human_positions[0]];
        for pair in human_positions.windows(2) {
            let prev_idx = pair[0];
            let idx = pair[1];
            let prev = &classified[prev_idx];
            let cur = &classified[idx];
            let gap = match (
                parse_ts_seconds(prev.timestamp.as_deref().unwrap_or("")),
                parse_ts_seconds(cur.timestamp.as_deref().unwrap_or("")),
            ) {
                (Some(a), Some(b)) => Some(b - a),
                _ => None,
            };
            if new_objective_cue(&cur.content, &cur.interaction_intent, gap) {
                boundaries.push(idx);
            }
        }
        for (b_i, start_idx) in boundaries.iter().enumerate() {
            let end_idx = boundaries.get(b_i + 1).copied().unwrap_or(total);
            if *start_idx >= end_idx || *start_idx >= total {
                continue;
            }
            let seg = &classified[*start_idx..end_idx];
            let objective_event = classified.get(*start_idx);
            let start_seq = seg.first().map(|e| e.seq).unwrap_or(1);
            let end_seq = seg.last().map(|e| e.seq).unwrap_or(start_seq);
            let fallback = session.title.clone().unwrap_or_default();
            let task = build_task_record(
                &session,
                seg,
                total,
                objective_event,
                &fallback,
                start_seq,
                end_seq,
                &budget,
            );
            tasks.push(task);
        }
    }
    Ok(tasks)
}

// ---------------------------------------------------------------------------
// Compact evidence selection
// ---------------------------------------------------------------------------

pub fn select_compact_evidence(
    task: &TaskRecord,
    events: &[ClassifiedEvent],
    budget: &EvidenceBudget,
) -> CompactEvidence {
    let in_range: Vec<&ClassifiedEvent> = events
        .iter()
        .filter(|e| e.seq >= task.event_start_seq && e.seq <= task.event_end_seq)
        .collect();
    let excluded_provenance = [
        "system_injected",
        "continuation_summary",
        "environment_context",
        "agent_instructions",
        "subagent_prompt",
        "diff_dump",
        "empty_content",
        "duplicate_ingestion",
    ];
    let final_assistant_event_id = task.resolution_evidence.final_assistant_event_id;
    let mut candidates: Vec<(u8, usize, EvidenceItem)> = Vec::new();
    let mut seen_hashes: HashSet<String> = HashSet::new();
    let mut omitted: BTreeMap<String, usize> = BTreeMap::new();

    for (idx, ev) in in_range.iter().enumerate() {
        if excluded_provenance.contains(&ev.provenance.as_str()) || ev.is_duplicate {
            continue;
        }
        if ev.role == "system" || ev.role == "developer" {
            continue;
        }
        let is_objective = task.objective_event_ids.contains(&ev.event_id);
        let is_final_assistant = final_assistant_event_id == Some(ev.event_id);
        let role;
        let priority;
        let max_chars;
        let mut error_category = None;

        if is_objective && ev.provenance == "human" {
            role = "human_request";
            priority = 0u8;
            max_chars = budget.max_human_chars;
        } else if is_final_assistant {
            role = "resolution_statement";
            priority = 1u8;
            max_chars = budget.max_final_statement_chars;
        } else if ev.is_error {
            role = "error_evidence";
            priority = 2u8;
            max_chars = budget.max_error_chars;
            error_category =
                Some(classify_error_content(ev.tool_name.as_deref(), &ev.content).to_string());
        } else if ev.event_type == "tool_use"
            && is_test_command(ev.tool_name.as_deref(), &ev.content)
        {
            role = "test_evidence";
            priority = 2u8;
            max_chars = budget.max_tool_args_chars;
        } else if ev.event_type == "tool_result" && {
            let l = ev.content.to_ascii_lowercase();
            l.contains("passed")
                || l.contains("failed")
                || l.contains("test result")
                || l.contains("failures")
        } {
            role = "test_evidence";
            priority = 2u8;
            max_chars = budget.max_tool_output_chars;
        } else if ev.provenance == "human" && text_cues_acceptance(&ev.content) {
            role = "human_acceptance";
            priority = 3u8;
            max_chars = budget.max_human_chars;
        } else if ev.provenance == "control_message"
            || (ev.provenance == "human"
                && matches!(
                    ev.interaction_intent.as_str(),
                    "correction" | "retry_instruction" | "rejection"
                ))
        {
            role = "human_intervention";
            priority = 3u8;
            max_chars = budget.max_human_chars;
        } else if ev.provenance == "human"
            && matches!(
                ev.interaction_intent.as_str(),
                "requirement_change" | "human_task"
            )
        {
            role = "later_requirement";
            priority = 3u8;
            max_chars = budget.max_human_chars;
        } else if ev.role == "assistant" && ev.event_type == "message" {
            role = "assistant_action";
            priority = 4u8;
            max_chars = budget.max_assistant_chars;
        } else if ev.event_type == "tool_use" {
            role = "tool_action";
            priority = 5u8;
            max_chars = budget.max_tool_args_chars;
        } else if ev.event_type == "tool_result" {
            role = "tool_result";
            priority = 5u8;
            max_chars = budget.max_tool_output_chars;
            if ev.is_error {
                error_category =
                    Some(classify_error_content(ev.tool_name.as_deref(), &ev.content).to_string());
            }
        } else {
            continue;
        }
        if !is_objective && !is_final_assistant {
            if let Some(h) = &ev.content_hash {
                if !seen_hashes.insert(h.clone()) {
                    *omitted.entry("duplicate_content".to_string()).or_insert(0) += 1;
                    continue;
                }
            }
        }
        let (content, truncated) = truncate_chars(&ev.content, max_chars);
        let item = EvidenceItem {
            event_id: ev.event_id,
            seq: ev.seq,
            timestamp: ev.timestamp.clone(),
            role: ev.role.clone(),
            event_type: ev.event_type.clone(),
            evidence_role: role.to_string(),
            tool_name: ev.tool_name.clone(),
            is_error: if ev.event_type == "tool_result" || ev.is_error {
                Some(ev.is_error)
            } else {
                None
            },
            error_category,
            content,
            truncated,
        };
        candidates.push((priority, idx, item));
    }

    // Ensure the objective is present even if it was omitted by range filters.
    if !candidates
        .iter()
        .any(|(_, _, i)| i.evidence_role == "human_request")
        && !task.objective.trim().is_empty()
        && !task.objective_event_ids.is_empty()
    {
        let (content, truncated) = truncate_chars(&task.objective, budget.max_human_chars);
        candidates.push((
            0,
            usize::MAX,
            EvidenceItem {
                event_id: task.objective_event_ids.first().copied().unwrap_or(0),
                seq: task.event_start_seq,
                timestamp: task.started_at.clone(),
                role: "user".to_string(),
                event_type: "message".to_string(),
                evidence_role: "human_request".to_string(),
                tool_name: None,
                is_error: None,
                error_category: None,
                content,
                truncated,
            },
        ));
    }

    candidates.sort_by_key(|(priority, idx, item)| (*priority, *idx, item.event_id));
    let mut selected: Vec<(usize, EvidenceItem)> = Vec::new();
    let mut used_chars = 0usize;
    let mut role_counts: HashMap<String, usize> = HashMap::new();
    for (priority, idx, item) in candidates {
        let item_chars = item.content.chars().count();
        let role_cap = match item.evidence_role.as_str() {
            "assistant_action" => 8usize,
            "tool_action" | "tool_result" => 24usize,
            "error_evidence" => 16usize,
            "test_evidence" => 12usize,
            "human_intervention" | "later_requirement" => 20usize,
            _ => 4usize,
        };
        let count = role_counts.get(&item.evidence_role).copied().unwrap_or(0);
        if count >= role_cap {
            *omitted
                .entry(format!("{}_cap", item.evidence_role))
                .or_insert(0) += 1;
            continue;
        }
        let must_keep = priority == 0 || item.evidence_role == "resolution_statement";
        if selected.len() >= budget.max_events && !must_keep {
            *omitted.entry("event_budget".to_string()).or_insert(0) += 1;
            continue;
        }
        if used_chars + item_chars > budget.max_total_chars && !must_keep {
            *omitted.entry("char_budget".to_string()).or_insert(0) += 1;
            continue;
        }
        // For must-keep items over the total char budget, truncate to remaining space.
        let mut item = item;
        if used_chars + item_chars > budget.max_total_chars && must_keep {
            let remaining = budget.max_total_chars.saturating_sub(used_chars);
            if remaining < 120 {
                *omitted.entry("char_budget".to_string()).or_insert(0) += 1;
                continue;
            }
            let (c, _) = truncate_chars(&item.content, remaining);
            item.content = c;
            item.truncated = true;
        }
        used_chars += item.content.chars().count();
        *role_counts.entry(item.evidence_role.clone()).or_insert(0) += 1;
        let order_idx = if idx == usize::MAX {
            usize::MAX / 2
        } else {
            idx
        };
        selected.push((order_idx, item));
    }
    selected.sort_by_key(|(idx, item)| (*idx, item.seq));
    let items: Vec<EvidenceItem> = selected.into_iter().map(|(_, i)| i).collect();
    let total_chars: usize = items.iter().map(|i| i.content.chars().count()).sum();
    let canonical = serde_json::to_string(&items).unwrap_or_default();
    let evidence_hash = sha256_hex(&canonical);
    CompactEvidence {
        task_key: task.task_key.clone(),
        evidence_selection_version: EVIDENCE_SELECTION_VERSION.to_string(),
        items,
        total_chars,
        estimated_tokens: total_chars.div_ceil(4),
        omitted_counts: omitted,
        evidence_hash,
    }
}

pub fn compact_evidence_for_task(
    conn: &Connection,
    task: &TaskRecord,
    budget: &EvidenceBudget,
) -> Result<CompactEvidence> {
    let events = load_classified_session_events(conn, &task.session_id, &task.source_name)?;
    Ok(select_compact_evidence(task, &events, budget))
}

// ---------------------------------------------------------------------------
// Persistence
// ---------------------------------------------------------------------------

fn json_or<T: Serialize>(value: &T, default: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| default.to_string())
}

pub fn persist_tasks(conn: &Connection, tasks: &[TaskRecord]) -> Result<PersistSummary> {
    let now = Utc::now().to_rfc3339();
    let mut summary = PersistSummary::default();
    for task in tasks {
        let title: String = task
            .objective
            .lines()
            .next()
            .unwrap_or("Untitled task")
            .chars()
            .take(120)
            .collect();
        let title = if title.trim().is_empty() {
            format!("Task {}", task.task_key)
        } else {
            title
        };
        let complexity = if task.event_count <= 10 {
            "low"
        } else if task.event_count <= 120 {
            "medium"
        } else {
            "high"
        };
        let existing: Option<i64> = conn
            .query_row(
                "SELECT id FROM tasks WHERE task_key = ?1",
                params![task.task_key],
                |r| r.get(0),
            )
            .optional()?;
        let task_id = if let Some(id) = existing {
            conn.execute(
                "UPDATE tasks SET project_id=?1, title=?2, objective=?3, category=?4, complexity=?5,
                    status='inconclusive', verification_coverage=0.0, updated_at=?6,
                    session_id=?7, event_start_seq=?8, event_end_seq=?9, source_name=?10,
                    model_configs_json=?11, requirements_json=?12, technologies_json=?13,
                    components_json=?14, attempt_count=?15, human_interventions_json=?16,
                    failure_categories_json=?17, resolution_evidence_json=?18,
                    outcome_classification=?19, reusability=?20, verification_readiness_json=?21,
                    confidence=?22, confidence_rationale=?23, provenance_json=?24
                 WHERE id=?25",
                params![
                    task.project_id,
                    title,
                    task.objective,
                    task.category,
                    complexity,
                    now,
                    task.session_id,
                    task.event_start_seq,
                    task.event_end_seq,
                    task.source_name,
                    json_or(&task.model_configs, "[]"),
                    json_or(&task.requirements, "[]"),
                    json_or(&task.technologies, "[]"),
                    json_or(&task.components, "[]"),
                    task.attempt_count,
                    json_or(&task.human_interventions, "[]"),
                    json_or(&task.failure_categories, "[]"),
                    json_or(&task.resolution_evidence, "{}"),
                    task.outcome_classification,
                    task.reusability,
                    json_or(&task.verification_readiness, "{}"),
                    task.confidence,
                    task.confidence_rationale,
                    json_or(
                        &serde_json::json!({
                            "segmentation_version": TASK_SEGMENTATION_VERSION,
                            "evidence_selection_version": EVIDENCE_SELECTION_VERSION,
                            "eligible_for_semantic": task.eligible_for_semantic,
                            "human_turns": task.human_turns,
                            "tool_calls": task.tool_calls,
                            "error_count": task.error_count,
                            "event_count": task.event_count,
                            "estimated_cost_usd": task.estimated_cost_usd,
                        }),
                        "{}"
                    ),
                    id
                ],
            )?;
            id
        } else {
            conn.execute(
                "INSERT INTO tasks (
                    project_id, title, objective, category, complexity, status,
                    verification_coverage, created_at, updated_at, task_key, session_id,
                    event_start_seq, event_end_seq, source_name, model_configs_json,
                    requirements_json, technologies_json, components_json, attempt_count,
                    human_interventions_json, failure_categories_json, resolution_evidence_json,
                    outcome_classification, reusability, verification_readiness_json, confidence,
                    confidence_rationale, provenance_json
                 ) VALUES (?1,?2,?3,?4,?5,'inconclusive',0.0,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26)",
                params![
                    task.project_id,
                    title,
                    task.objective,
                    task.category,
                    complexity,
                    now,
                    now,
                    task.task_key,
                    task.session_id,
                    task.event_start_seq,
                    task.event_end_seq,
                    task.source_name,
                    json_or(&task.model_configs, "[]"),
                    json_or(&task.requirements, "[]"),
                    json_or(&task.technologies, "[]"),
                    json_or(&task.components, "[]"),
                    task.attempt_count,
                    json_or(&task.human_interventions, "[]"),
                    json_or(&task.failure_categories, "[]"),
                    json_or(&task.resolution_evidence, "{}"),
                    task.outcome_classification,
                    task.reusability,
                    json_or(&task.verification_readiness, "{}"),
                    task.confidence,
                    task.confidence_rationale,
                    json_or(
                        &serde_json::json!({
                            "segmentation_version": TASK_SEGMENTATION_VERSION,
                            "evidence_selection_version": EVIDENCE_SELECTION_VERSION,
                            "eligible_for_semantic": task.eligible_for_semantic,
                            "human_turns": task.human_turns,
                            "tool_calls": task.tool_calls,
                            "error_count": task.error_count,
                            "event_count": task.event_count,
                            "estimated_cost_usd": task.estimated_cost_usd,
                        }),
                        "{}"
                    )
                ],
            )?;
            conn.query_row(
                "SELECT id FROM tasks WHERE task_key = ?1",
                params![task.task_key],
                |r| r.get(0),
            )?
        };
        conn.execute(
            "INSERT OR IGNORE INTO task_sessions (task_id, session_id) VALUES (?1, ?2)",
            params![task_id, task.session_id],
        )?;
        conn.execute(
            "DELETE FROM task_events WHERE task_id = ?1",
            params![task_id],
        )?;
        for ev in &task.evidence_refs {
            if ev.event_id <= 0 {
                continue;
            }
            conn.execute(
                "INSERT OR IGNORE INTO task_events (task_id, event_id, seq, evidence_role)
                 VALUES (?1, ?2, ?3, ?4)",
                params![task_id, ev.event_id, ev.seq, ev.evidence_role],
            )?;
            summary.task_events_written += 1;
        }
        summary.tasks_upserted += 1;
    }
    summary.relationships_written = persist_relationships(conn, tasks)?;
    Ok(summary)
}

pub fn build_relationships(tasks: &[TaskRecord]) -> Vec<TaskRelationship> {
    let mut by_project: HashMap<i64, Vec<&TaskRecord>> = HashMap::new();
    for t in tasks {
        if let Some(pid) = t.project_id {
            by_project.entry(pid).or_default().push(t);
        }
    }
    let mut all_edges: Vec<TaskRelationship> = Vec::new();
    for (_, group) in by_project {
        let mut edges: Vec<(String, String, f64, serde_json::Value)> = Vec::new();
        for i in 0..group.len() {
            for j in (i + 1)..group.len() {
                let a = group[i];
                let b = group[j];
                if a.task_key == b.task_key {
                    continue;
                }
                let gap_hours = match (
                    parse_ts_seconds(a.started_at.as_deref().unwrap_or("")),
                    parse_ts_seconds(b.started_at.as_deref().unwrap_or("")),
                ) {
                    (Some(x), Some(y)) => Some(((y - x).abs() as f64) / 3600.0),
                    _ => None,
                };
                if let Some(gap) = gap_hours {
                    if gap > 24.0 * 14.0 {
                        continue;
                    }
                }
                let ta = objective_keywords(&a.objective);
                let tb = objective_keywords(&b.objective);
                let jac = jaccard(&ta, &tb);
                let a_comp: HashSet<String> = a
                    .components
                    .iter()
                    .map(|s| s.to_ascii_lowercase())
                    .collect();
                let b_comp: HashSet<String> = b
                    .components
                    .iter()
                    .map(|s| s.to_ascii_lowercase())
                    .collect();
                let shared: Vec<String> = a_comp.intersection(&b_comp).cloned().collect();
                let strong = (!shared.is_empty() && jac >= 0.2) || shared.len() >= 2 || jac >= 0.45;
                if !strong {
                    continue;
                }
                let shared_score = (shared.len().min(3) as f64) / 3.0;
                let time_score = gap_hours
                    .map(|g| (1.0 - (g / (24.0 * 14.0))).max(0.0))
                    .unwrap_or(0.2);
                let confidence = (0.45 * shared_score + 0.35 * jac + 0.2 * time_score).min(0.95);
                let evidence = serde_json::json!({
                    "shared_component_count": shared.len(),
                    "shared_components": shared,
                    "objective_token_jaccard": jac,
                    "gap_hours": gap_hours,
                    "from_event_id": a.objective_event_ids.first(),
                    "to_event_id": b.objective_event_ids.first(),
                    "from_session_id": a.session_id,
                    "to_session_id": b.session_id,
                });
                let (from, to) = if a.task_key < b.task_key {
                    (a.task_key.clone(), b.task_key.clone())
                } else {
                    (b.task_key.clone(), a.task_key.clone())
                };
                edges.push((from, to, confidence, evidence));
            }
        }
        // Bound degree per task to avoid transitive cluster collapse.
        let mut degree: HashMap<String, usize> = HashMap::new();
        edges.sort_by(|x, y| y.2.partial_cmp(&x.2).unwrap_or(std::cmp::Ordering::Equal));
        for (from, to, confidence, evidence) in edges {
            if degree.get(&from).copied().unwrap_or(0) >= 3
                || degree.get(&to).copied().unwrap_or(0) >= 3
            {
                continue;
            }
            *degree.entry(from.clone()).or_insert(0) += 1;
            *degree.entry(to.clone()).or_insert(0) += 1;
            all_edges.push(TaskRelationship {
                from_task_key: from,
                to_task_key: to,
                relation_type: "candidate_similar_task".to_string(),
                confidence,
                evidence,
                status: "candidate".to_string(),
            });
        }
    }
    all_edges
}

pub fn persist_relationships(conn: &Connection, tasks: &[TaskRecord]) -> Result<usize> {
    let mut id_by_key: HashMap<String, i64> = HashMap::new();
    for t in tasks {
        if let Some(id) = conn
            .query_row(
                "SELECT id FROM tasks WHERE task_key = ?1",
                params![t.task_key],
                |r| r.get::<_, i64>(0),
            )
            .optional()?
        {
            id_by_key.insert(t.task_key.clone(), id);
        }
    }
    let now = Utc::now().to_rfc3339();
    let edges = build_relationships(tasks);
    let mut written = 0usize;
    for edge in edges {
        let (Some(from_id), Some(to_id)) = (
            id_by_key.get(&edge.from_task_key),
            id_by_key.get(&edge.to_task_key),
        ) else {
            continue;
        };
        conn.execute(
            "INSERT INTO task_relationships (from_task_id, to_task_id, relation_type, confidence, evidence_json, status, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7)
             ON CONFLICT(from_task_id, to_task_id, relation_type) DO UPDATE SET
                confidence = excluded.confidence, evidence_json = excluded.evidence_json,
                status = excluded.status",
            params![
                from_id,
                to_id,
                edge.relation_type,
                edge.confidence,
                serde_json::to_string(&edge.evidence).unwrap_or_else(|_| "{}".to_string()),
                edge.status,
                now
            ],
        )?;
        written += 1;
    }
    Ok(written)
}

pub fn load_tasks(conn: &Connection, filter: Option<&TaskFilter>) -> Result<Vec<TaskRecord>> {
    let mut sql = String::from(
        "SELECT id, task_key, project_id, title, objective, category, status, created_at, updated_at,
                session_id, event_start_seq, event_end_seq, source_name, model_configs_json,
                requirements_json, technologies_json, components_json, attempt_count,
                human_interventions_json, failure_categories_json, resolution_evidence_json,
                outcome_classification, reusability, verification_readiness_json, confidence,
                confidence_rationale, provenance_json, semantic_status, semantic_result_json,
                analysis_cache_key
         FROM tasks WHERE task_key IS NOT NULL",
    );
    let mut args: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(f) = filter {
        if let Some(key) = &f.task_key {
            sql.push_str(&format!(" AND task_key = ?{}", args.len() + 1));
            args.push(rusqlite::types::Value::Text(key.clone()));
        }
        if let Some(sid) = &f.session_id {
            sql.push_str(&format!(" AND session_id = ?{}", args.len() + 1));
            args.push(rusqlite::types::Value::Text(sid.clone()));
        }
        if let Some(pid) = f.project_id {
            sql.push_str(&format!(" AND project_id = ?{}", args.len() + 1));
            args.push(rusqlite::types::Value::Integer(pid));
        }
        if let Some(src) = &f.source {
            sql.push_str(&format!(" AND source_name = ?{}", args.len() + 1));
            args.push(rusqlite::types::Value::Text(src.clone()));
        }
        if let Some(from) = &f.from {
            sql.push_str(&format!(
                " AND substr(COALESCE(updated_at,''),1,10) >= ?{}",
                args.len() + 1
            ));
            args.push(rusqlite::types::Value::Text(from.clone()));
        }
        if let Some(to) = &f.to {
            sql.push_str(&format!(
                " AND substr(COALESCE(updated_at,''),1,10) <= ?{}",
                args.len() + 1
            ));
            args.push(rusqlite::types::Value::Text(to.clone()));
        }
        if let Some(status) = &f.semantic_status {
            sql.push_str(&format!(" AND semantic_status = ?{}", args.len() + 1));
            args.push(rusqlite::types::Value::Text(status.clone()));
        }
    }
    sql.push_str(" ORDER BY COALESCE(updated_at,'') ASC, task_key ASC");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), |r| {
        let parse_json = |idx: usize| -> serde_json::Value {
            r.get::<_, Option<String>>(idx)
                .ok()
                .flatten()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or(serde_json::Value::Null)
        };
        let model_configs: Vec<String> = serde_json::from_value(parse_json(13)).unwrap_or_default();
        let requirements: Vec<String> = serde_json::from_value(parse_json(14)).unwrap_or_default();
        let technologies: Vec<String> = serde_json::from_value(parse_json(15)).unwrap_or_default();
        let components: Vec<String> = serde_json::from_value(parse_json(16)).unwrap_or_default();
        let human_interventions: Vec<HumanIntervention> =
            serde_json::from_value(parse_json(18)).unwrap_or_default();
        let failure_categories: Vec<String> =
            serde_json::from_value(parse_json(19)).unwrap_or_default();
        let resolution_evidence: ResolutionEvidence =
            serde_json::from_value(parse_json(20)).unwrap_or_default();
        let verification_readiness: VerificationReadiness =
            serde_json::from_value(parse_json(23)).unwrap_or_default();
        let provenance = parse_json(26);
        let eligible = provenance
            .get("eligible_for_semantic")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let human_turns = provenance
            .get("human_turns")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let tool_calls = provenance
            .get("tool_calls")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let error_count = provenance
            .get("error_count")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let event_count = provenance
            .get("event_count")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let estimated_cost = provenance
            .get("estimated_cost_usd")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0);
        let session_id: String = r.get::<_, Option<String>>(9)?.unwrap_or_default();
        let semantic_result: Option<serde_json::Value> = r
            .get::<_, Option<String>>(28)?
            .and_then(|s| serde_json::from_str(&s).ok());
        Ok(TaskRecord {
            task_key: r.get(1)?,
            db_task_id: Some(r.get(0)?),
            session_id: session_id.clone(),
            session_ids: vec![session_id],
            project_id: r.get(2)?,
            source_name: r.get::<_, Option<String>>(12)?.unwrap_or_default(),
            model_configs,
            started_at: None,
            ended_at: None,
            event_start_seq: r.get::<_, Option<i64>>(10)?.unwrap_or(0),
            event_end_seq: r.get::<_, Option<i64>>(11)?.unwrap_or(0),
            event_count,
            objective: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
            objective_event_ids: Vec::new(),
            category: r
                .get::<_, Option<String>>(5)?
                .unwrap_or_else(|| "other".to_string()),
            requirements,
            requirement_event_ids: Vec::new(),
            technologies,
            components,
            attempt_count: r.get::<_, Option<i64>>(17)?.unwrap_or(1),
            human_interventions,
            failure_categories,
            resolution_evidence,
            outcome_classification: r
                .get::<_, Option<String>>(21)?
                .unwrap_or_else(|| "inconclusive".to_string()),
            reusability: r
                .get::<_, Option<String>>(22)?
                .unwrap_or_else(|| "unknown".to_string()),
            verification_readiness,
            confidence: r.get::<_, Option<f64>>(24)?.unwrap_or(0.0),
            confidence_rationale: r.get::<_, Option<String>>(25)?.unwrap_or_default(),
            human_turns,
            tool_calls,
            error_count,
            estimated_cost_usd: estimated_cost,
            eligible_for_semantic: eligible,
            evidence_refs: Vec::new(),
            semantic_status: r
                .get::<_, Option<String>>(27)?
                .unwrap_or_else(|| "unanalyzed".to_string()),
            semantic_result,
            analysis_cache_key: r.get(29)?,
            related_tasks: Vec::new(),
        })
    })?;
    let mut tasks = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    for task in &mut tasks {
        if let Some(id) = task.db_task_id {
            let mut ev_stmt = conn.prepare(
                "SELECT event_id, seq, evidence_role FROM task_events WHERE task_id = ?1 ORDER BY seq ASC",
            )?;
            let refs = ev_stmt.query_map(params![id], |r| {
                Ok(TaskEventRef {
                    event_id: r.get(0)?,
                    seq: r.get(1)?,
                    evidence_role: r.get(2)?,
                })
            })?;
            task.evidence_refs = refs.collect::<rusqlite::Result<Vec<_>>>()?;
            if let Some(first) = task.evidence_refs.first() {
                if let Some(obj_id) = task.objective_event_ids.first() {
                    let _ = obj_id;
                }
                let _ = first;
            }
            // Hydrate objective event ids and timestamps from task_events/events.
            let mut obj_stmt = conn.prepare(
                "SELECT te.event_id, e.seq, e.timestamp FROM task_events te JOIN events e ON e.id=te.event_id
                 WHERE te.task_id=?1 AND te.evidence_role='human_request' ORDER BY te.seq ASC",
            )?;
            let obj_rows = obj_stmt.query_map(params![id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })?;
            for row in obj_rows {
                let (eid, seq, ts) = row?;
                if task.objective_event_ids.is_empty() {
                    task.event_start_seq = task.event_start_seq.min(seq);
                }
                task.objective_event_ids.push(eid);
                if task.started_at.is_none() {
                    task.started_at = ts;
                }
            }
            let mut req_stmt = conn.prepare(
                "SELECT te.event_id FROM task_events te WHERE te.task_id=?1 AND te.evidence_role IN ('later_requirement','human_intervention') ORDER BY te.seq ASC",
            )?;
            let req_rows = req_stmt.query_map(params![id], |r| r.get::<_, i64>(0))?;
            for row in req_rows {
                task.requirement_event_ids.push(row?);
            }
            let mut rel_stmt = conn.prepare(
                "SELECT r.from_task_id, r.to_task_id, r.relation_type, r.confidence, r.evidence_json, r.status,
                        tf.task_key, tt.task_key
                 FROM task_relationships r
                 JOIN tasks tf ON tf.id = r.from_task_id
                 JOIN tasks tt ON tt.id = r.to_task_id
                 WHERE r.from_task_id = ?1 OR r.to_task_id = ?1",
            )?;
            let rel_rows = rel_stmt.query_map(params![id], |r| {
                Ok(TaskRelationship {
                    from_task_key: r.get(6)?,
                    to_task_key: r.get(7)?,
                    relation_type: r.get(2)?,
                    confidence: r.get(3)?,
                    evidence: serde_json::from_str(
                        &r.get::<_, String>(4).unwrap_or_else(|_| "{}".to_string()),
                    )
                    .unwrap_or(serde_json::Value::Null),
                    status: r.get(5)?,
                })
            })?;
            task.related_tasks = rel_rows.collect::<rusqlite::Result<Vec<_>>>()?;
        }
    }
    Ok(tasks)
}

pub fn get_task(conn: &Connection, task_key: &str) -> Result<Option<TaskRecord>> {
    let filter = TaskFilter {
        task_key: Some(task_key.to_string()),
        ..Default::default()
    };
    Ok(load_tasks(conn, Some(&filter))?.into_iter().next())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_added_by_an_agent_is_not_a_request() {
        assert!(is_agent_injected(
            "<task-notification> <task-id>b1</task-id>"
        ));
        assert!(is_agent_injected(
            "Base directory for this skill: C:/x # Charts"
        ));
        assert!(is_agent_injected(
            "[Image: original 2890x1000, displayed at 2000x692.]"
        ));
        assert!(!is_agent_injected(
            "change the base directory for this skill"
        ));
    }

    #[test]
    fn classification_helpers_are_deterministic() {
        assert_eq!(
            classify_error_content(
                Some("Bash"),
                "Exit code 1\nTraceback (most recent call last):\n  File"
            ),
            "runtime_exception"
        );
        assert_eq!(
            classify_error_content(Some("Edit"), "String to replace not found in file"),
            "edit_mismatch"
        );
        assert_eq!(classify_error_content(Some("Bash"), ""), "empty_result");
        assert!(is_test_command(
            Some("Bash"),
            "{\"command\":\"uv run pytest tests -q\"}"
        ));
        assert!(!is_test_command(
            Some("Read"),
            "{\"file_path\":\"src/main.rs\"}"
        ));
        let techs = detect_technologies("Use Python and pytest with SQLite");
        assert!(techs.contains(&"Python".to_string()));
        assert!(techs.contains(&"pytest".to_string()));
        assert!(techs.contains(&"SQLite".to_string()));
    }

    #[test]
    fn evidence_budget_is_respected() {
        let budget = EvidenceBudget {
            max_total_chars: 500,
            max_events: 4,
            ..EvidenceBudget::default()
        };
        let task = TaskRecord {
            task_key: "t_test".to_string(),
            db_task_id: None,
            session_id: "s1".to_string(),
            session_ids: vec!["s1".to_string()],
            project_id: None,
            source_name: "claude_code".to_string(),
            model_configs: vec![],
            started_at: None,
            ended_at: None,
            event_start_seq: 1,
            event_end_seq: 10,
            event_count: 10,
            objective: "Fix the bug in the parser".to_string(),
            objective_event_ids: vec![1],
            category: "bug_fix_debug".to_string(),
            requirements: vec![],
            requirement_event_ids: vec![],
            technologies: vec![],
            components: vec![],
            attempt_count: 1,
            human_interventions: vec![],
            failure_categories: vec![],
            resolution_evidence: ResolutionEvidence::default(),
            outcome_classification: "inconclusive".to_string(),
            reusability: "low".to_string(),
            verification_readiness: VerificationReadiness::default(),
            confidence: 0.5,
            confidence_rationale: "test".to_string(),
            human_turns: 1,
            tool_calls: 0,
            error_count: 0,
            estimated_cost_usd: 0.0,
            eligible_for_semantic: true,
            evidence_refs: vec![],
            semantic_status: "unanalyzed".to_string(),
            semantic_result: None,
            analysis_cache_key: None,
            related_tasks: vec![],
        };
        let mut events = Vec::new();
        for seq in 1..=10 {
            events.push(ClassifiedEvent {
                event_id: seq,
                session_id: "s1".to_string(),
                seq,
                timestamp: None,
                role: if seq == 1 {
                    "user".to_string()
                } else {
                    "assistant".to_string()
                },
                event_type: "message".to_string(),
                model: None,
                content: format!("event {} {}", seq, "x".repeat(300)),
                tool_name: None,
                is_error: false,
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                provenance: if seq == 1 {
                    "human".to_string()
                } else {
                    "assistant".to_string()
                },
                provenance_reason: None,
                content_hash: Some(sha256_hex(&format!("event {} {}", seq, "x".repeat(300)))),
                is_duplicate: false,
                duplicate_of_seq: None,
                duplicate_kind: None,
                interaction_intent: if seq == 1 {
                    "human_task".to_string()
                } else {
                    "not_applicable".to_string()
                },
                intent_confidence: 0.7,
                intent_classification: "inferred".to_string(),
            });
        }
        let ev = select_compact_evidence(&task, &events, &budget);
        assert!(ev.total_chars <= budget.max_total_chars);
        assert!(ev.items.len() <= budget.max_events);
        assert!(ev.items.iter().any(|i| i.evidence_role == "human_request"));
    }
}
