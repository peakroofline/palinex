//! Isolated development fixtures for semantic analysis controls.
//!
//! This module never calls an external provider and never writes to production
//! tables. It exposes read-only local estimates/previews plus a clearly labeled
//! synthetic fixture job used to exercise progress, cancellation, failure,
//! skipping, cache-hit and completed-result UI states before the semantic
//! intelligence backend integration is available.

use anyhow::Result;
use rusqlite::{named_params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

use crate::date_range::DateRange;

#[derive(Debug, Clone, Deserialize)]
pub struct SemanticScope {
    pub project_id: Option<i64>,
    pub source: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PrivacyRule {
    pub key: String,
    pub label: String,
    pub description: String,
    pub default_enabled: bool,
}

#[derive(Debug, Serialize)]
pub struct RedactedPreviewRow {
    pub session_id: String,
    pub source_name: String,
    pub project_id: Option<i64>,
    pub date_bucket: Option<String>,
    pub role: String,
    pub redacted_text: String,
    pub redactions: Vec<String>,
    pub truncated: bool,
}

#[derive(Debug, Serialize)]
pub struct SemanticStatus {
    pub fixture_only: bool,
    pub backend_integration: String,
    pub fireworks_configured: bool,
    pub fireworks_base_url: String,
    pub range_from: Option<String>,
    pub range_to: Option<String>,
    pub project_id: Option<i64>,
    pub source: Option<String>,
    pub eligible_sessions: i64,
    pub eligible_tasks: i64,
    pub candidate_human_messages: i64,
    pub analysis_modes: Vec<ModeOption>,
    pub privacy_exclusions: Vec<PrivacyRule>,
    pub estimated_input_tokens: i64,
    pub estimated_output_tokens: i64,
    pub estimated_cost_usd: f64,
    pub pricing_note: String,
    pub input_rate_per_million_usd: f64,
    pub output_rate_per_million_usd: f64,
    pub default_spending_limit_usd: f64,
    pub start_enabled: bool,
    pub start_blocked_reason: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ModeOption {
    pub key: String,
    pub label: String,
    pub description: String,
}

#[derive(Debug, Serialize)]
pub struct SemanticPreview {
    pub fixture_only: bool,
    pub notice: String,
    pub rows: Vec<RedactedPreviewRow>,
    pub redaction_counts: Vec<(String, i64)>,
    pub sampled_sessions: i64,
    pub total_eligible_sessions: i64,
    pub estimated_input_tokens: i64,
    pub estimated_cost_usd: f64,
}

#[derive(Debug, Serialize)]
pub struct FixtureTask {
    pub task_key: String,
    pub session_id: String,
    pub source_name: String,
    pub project_id: Option<i64>,
    pub date_bucket: String,
    pub status: String,
    pub cache_hit: bool,
    pub error: Option<String>,
    pub summary: String,
}

#[derive(Debug, Serialize)]
pub struct SemanticFixture {
    pub fixture: bool,
    pub warning: String,
    pub job_id: String,
    pub mode: String,
    pub spending_limit_usd: f64,
    pub estimated_cost_usd: f64,
    pub tasks: Vec<FixtureTask>,
    pub findings: Vec<FixtureFinding>,
}

#[derive(Debug, Serialize)]
pub struct FixtureFinding {
    pub title: String,
    pub summary: String,
    pub classification: String,
    pub evidence_task_keys: Vec<String>,
}

fn scope_clause(session_alias: &str) -> String {
    format!(
        "(:project IS NULL OR {session_alias}.project_id = :project) \
         AND (:source IS NULL OR {session_alias}.source_name = :source) \
         AND (:from IS NULL OR (substr({session_alias}.started_at,1,10) >= :from)) \
         AND (:to IS NULL OR (substr({session_alias}.started_at,1,10) <= :to))"
    )
}

fn normalize_scope(scope: &SemanticScope) -> (Option<i64>, Option<String>) {
    let source = scope
        .source
        .as_deref()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());
    (scope.project_id, source)
}

pub fn get_semantic_status(
    conn: &Connection,
    fireworks_configured: bool,
    fireworks_base_url: &str,
    range: &DateRange,
    scope: &SemanticScope,
) -> Result<SemanticStatus> {
    let (project, source) = normalize_scope(scope);
    let clause = scope_clause("s");
    let eligible_sessions: i64 = conn.query_row(
        &format!(
            "SELECT COUNT(*) FROM sessions s
             WHERE s.started_at IS NOT NULL AND s.started_at != '' AND {clause}"
        ),
        named_params! {
            ":project": project,
            ":source": source.as_deref(),
            ":from": range.from.as_deref(),
            ":to": range.to.as_deref(),
        },
        |r| r.get(0),
    )?;
    let (candidate_human_messages, human_chars): (i64, i64) = conn.query_row(
        &format!(
            "SELECT COUNT(*), COALESCE(SUM(LENGTH(COALESCE(e.content,''))),0)
             FROM events e JOIN sessions s ON s.id = e.session_id
             WHERE e.role = 'user' AND e.event_type = 'message'
               AND e.content IS NOT NULL AND TRIM(e.content) != ''
               AND {clause}"
        ),
        named_params! {
            ":project": project,
            ":source": source.as_deref(),
            ":from": range.from.as_deref(),
            ":to": range.to.as_deref(),
        },
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let eligible_tasks: i64 = if crate::adapters::table_exists(conn, "tasks")? {
        conn.query_row(
            "SELECT COUNT(*) FROM tasks t WHERE (:project IS NULL OR t.project_id = :project)",
            named_params! { ":project": project },
            |r| r.get(0),
        )?
    } else {
        0
    };
    let estimated_tasks = if eligible_tasks > 0 {
        eligible_tasks
    } else {
        candidate_human_messages.max(eligible_sessions)
    };
    let estimated_input_tokens =
        ((human_chars / 4).max(estimated_tasks * 1800)).clamp(0, 50_000_000);
    let estimated_output_tokens = estimated_tasks * 300;
    let input_rate = 0.50_f64;
    let output_rate = 2.00_f64;
    let estimated_cost_usd = estimated_input_tokens as f64 / 1_000_000.0 * input_rate
        + estimated_output_tokens as f64 / 1_000_000.0 * output_rate;

    let privacy_exclusions = vec![
        PrivacyRule {
            key: "emails".to_string(),
            label: "Email addresses".to_string(),
            description: "Replace email-like tokens with [EMAIL].".to_string(),
            default_enabled: true,
        },
        PrivacyRule {
            key: "local_paths".to_string(),
            label: "Local file paths".to_string(),
            description: "Replace path-like tokens with [PATH].".to_string(),
            default_enabled: true,
        },
        PrivacyRule {
            key: "urls".to_string(),
            label: "URLs".to_string(),
            description: "Replace http/https URLs with [URL].".to_string(),
            default_enabled: true,
        },
        PrivacyRule {
            key: "secrets".to_string(),
            label: "Secret-like tokens".to_string(),
            description: "Replace key/token/password patterns and long opaque strings with [SECRET].".to_string(),
            default_enabled: true,
        },
        PrivacyRule {
            key: "tool_outputs".to_string(),
            label: "Raw tool outputs".to_string(),
            description: "Exclude raw tool results and code bodies; only compressed tool sequences are eligible.".to_string(),
            default_enabled: true,
        },
    ];

    let start_enabled = false;
    let start_blocked_reason = Some(
        "Semantic backend integration is not active. No conversation content is uploaded automatically."
            .to_string(),
    );

    Ok(SemanticStatus {
        fixture_only: true,
        backend_integration: "development_fixture".to_string(),
        fireworks_configured,
        fireworks_base_url: fireworks_base_url.to_string(),
        range_from: range.from.clone(),
        range_to: range.to.clone(),
        project_id: project,
        source,
        eligible_sessions,
        eligible_tasks,
        candidate_human_messages,
        analysis_modes: vec![
            ModeOption {
                key: "task_level_redacted".to_string(),
                label: "Task-level redacted pass".to_string(),
                description: "Redacted candidate human messages plus compressed tool sequence per task segment.".to_string(),
            },
            ModeOption {
                key: "error_episode_redacted".to_string(),
                label: "Error episode pass".to_string(),
                description: "Redacted error windows to cluster failure causes and prevention ideas.".to_string(),
            },
            ModeOption {
                key: "fixture_demo".to_string(),
                label: "Synthetic development fixture".to_string(),
                description: "Clearly labeled synthetic tasks to test progress, cancellation and result states. Not real findings.".to_string(),
            },
        ],
        privacy_exclusions,
        estimated_input_tokens,
        estimated_output_tokens,
        estimated_cost_usd,
        pricing_note: "Hypothetical estimate using $0.50/M input and $2.00/M output tokens; not billing and not a quote.".to_string(),
        input_rate_per_million_usd: input_rate,
        output_rate_per_million_usd: output_rate,
        default_spending_limit_usd: 25.0,
        start_enabled,
        start_blocked_reason,
    })
}

fn redact_token(token: &str) -> Option<(&'static str, String)> {
    let trimmed = token.trim_matches(|c: char| {
        !c.is_alphanumeric()
            && c != '/'
            && c != '\\'
            && c != '.'
            && c != ':'
            && c != '_'
            && c != '-'
            && c != '@'
    });
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_lowercase();
    let is_secret = lower.starts_with("sk-")
        || lower.starts_with("ghp_")
        || lower.starts_with("github_pat_")
        || lower.contains("api_key=")
        || lower.contains("apikey=")
        || lower.contains("password=")
        || lower.contains("secret=")
        || lower.contains("token=")
        || trimmed.len() >= 36
            && trimmed
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if is_secret {
        return Some(("[SECRET]", trimmed.to_string()));
    }
    if trimmed.contains('@') && trimmed.contains('.') && !trimmed.starts_with('@') {
        return Some(("[EMAIL]", trimmed.to_string()));
    }
    if lower.starts_with("http://") || lower.starts_with("https://") || lower.contains("://") {
        return Some(("[URL]", trimmed.to_string()));
    }
    if (trimmed.contains('/') || trimmed.contains('\\'))
        && trimmed.len() > 3
        && !lower.starts_with("and/or")
        && trimmed.chars().filter(|c| c.is_alphanumeric()).count() >= 2
    {
        return Some(("[PATH]", trimmed.to_string()));
    }
    None
}

pub fn redact_text_for_preview(text: &str) -> (String, Vec<String>, bool) {
    let mut out = String::new();
    let mut kinds: Vec<String> = Vec::new();
    let mut count = 0usize;
    for chunk in text.split_inclusive(|c: char| c.is_whitespace()) {
        let leading_len = chunk.len() - chunk.trim_start().len();
        let trailing_len = chunk.len() - chunk.trim_end().len();
        let core = chunk.trim();
        let leading = &chunk[..leading_len.min(chunk.len())];
        let trailing = if trailing_len <= chunk.len().saturating_sub(leading_len) {
            &chunk[chunk.len() - trailing_len..]
        } else {
            ""
        };
        if core.is_empty() {
            out.push_str(chunk);
            continue;
        }
        if let Some((replacement, _matched)) = redact_token(core) {
            let kind = replacement
                .trim_matches(|c| c == '[' || c == ']')
                .to_string();
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
            out.push_str(leading);
            out.push_str(replacement);
            out.push_str(trailing);
            count += 1;
        } else {
            out.push_str(chunk);
        }
        if out.len() > 520 {
            break;
        }
    }
    let truncated = text.len() > out.len() || out.len() > 520;
    let mut final_out = out;
    if final_out.chars().count() > 520 {
        final_out = final_out.chars().take(517).collect::<String>() + "…";
    }
    let _ = count;
    (final_out, kinds, truncated)
}

pub fn get_semantic_preview(
    conn: &Connection,
    range: &DateRange,
    scope: &SemanticScope,
) -> Result<SemanticPreview> {
    let (project, source) = normalize_scope(scope);
    let clause = scope_clause("s");
    let total_eligible_sessions: i64 = conn.query_row(
        &format!(
            "SELECT COUNT(*) FROM sessions s
             WHERE s.started_at IS NOT NULL AND s.started_at != '' AND {clause}"
        ),
        named_params! {
            ":project": project,
            ":source": source.as_deref(),
            ":from": range.from.as_deref(),
            ":to": range.to.as_deref(),
        },
        |r| r.get(0),
    )?;
    let sql = format!(
        "SELECT e.session_id, s.source_name, s.project_id, substr(COALESCE(e.timestamp, s.started_at),1,10),
                e.role, e.content
         FROM events e JOIN sessions s ON s.id = e.session_id
         WHERE e.role = 'user' AND e.event_type = 'message'
           AND e.content IS NOT NULL AND TRIM(e.content) != ''
           AND {clause}
         ORDER BY COALESCE(e.timestamp, s.started_at) DESC, e.session_id ASC, e.seq DESC
         LIMIT 120"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            named_params! {
                ":project": project,
                ":source": source.as_deref(),
                ":from": range.from.as_deref(),
                ":to": range.to.as_deref(),
            },
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let mut seen_contents: HashSet<String> = HashSet::new();
    let mut preview_rows: Vec<RedactedPreviewRow> = Vec::new();
    let mut sessions_sampled: HashSet<String> = HashSet::new();
    let mut redaction_counts: HashMap<String, i64> = HashMap::new();
    for (session_id, source_name, project_id, date_bucket, role, content) in rows {
        let trimmed = content.trim();
        let lower = trimmed.to_lowercase();
        if lower.contains("<system-reminder>")
            || lower.contains("this session is being continued")
            || lower.contains("<environment_context>")
            || lower.contains("# agents.md instructions")
            || lower.starts_with("<diff")
            || trimmed.len() < 12
        {
            continue;
        }
        if !seen_contents.insert(trimmed.chars().take(240).collect::<String>()) {
            continue;
        }
        let (redacted_text, kinds, truncated) = redact_text_for_preview(trimmed);
        for k in &kinds {
            *redaction_counts.entry(k.clone()).or_insert(0) += 1;
        }
        sessions_sampled.insert(session_id.clone());
        preview_rows.push(RedactedPreviewRow {
            session_id,
            source_name,
            project_id,
            date_bucket,
            role,
            redacted_text,
            redactions: kinds,
            truncated,
        });
        if preview_rows.len() >= 5 {
            break;
        }
    }
    let status = get_semantic_status(conn, false, "", range, scope)?;
    Ok(SemanticPreview {
        fixture_only: true,
        notice: "Local redacted preview only. No data has been sent to Fireworks or any external service.".to_string(),
        rows: preview_rows,
        redaction_counts: redaction_counts.into_iter().collect(),
        sampled_sessions: sessions_sampled.len() as i64,
        total_eligible_sessions,
        estimated_input_tokens: status.estimated_input_tokens,
        estimated_cost_usd: status.estimated_cost_usd,
    })
}

pub fn get_semantic_fixture(mode: &str, spending_limit_usd: f64) -> SemanticFixture {
    let tasks = vec![
        FixtureTask {
            task_key: "fixture-task-001".to_string(),
            session_id: "fixture-session-a".to_string(),
            source_name: "synthetic_source".to_string(),
            project_id: Some(1),
            date_bucket: "2026-01-01".to_string(),
            status: "completed".to_string(),
            cache_hit: false,
            error: None,
            summary: "Synthetic task objective: add input validation to a fixture endpoint."
                .to_string(),
        },
        FixtureTask {
            task_key: "fixture-task-002".to_string(),
            session_id: "fixture-session-b".to_string(),
            source_name: "synthetic_source".to_string(),
            project_id: Some(1),
            date_bucket: "2026-01-02".to_string(),
            status: "completed".to_string(),
            cache_hit: true,
            error: None,
            summary: "Cached synthetic result reused from analysis_cache.".to_string(),
        },
        FixtureTask {
            task_key: "fixture-task-003".to_string(),
            session_id: "fixture-session-c".to_string(),
            source_name: "synthetic_source".to_string(),
            project_id: Some(2),
            date_bucket: "2026-01-03".to_string(),
            status: "skipped".to_string(),
            cache_hit: false,
            error: None,
            summary: "Skipped synthetic task: redaction left no eligible candidate messages."
                .to_string(),
        },
        FixtureTask {
            task_key: "fixture-task-004".to_string(),
            session_id: "fixture-session-d".to_string(),
            source_name: "synthetic_source".to_string(),
            project_id: Some(2),
            date_bucket: "2026-01-04".to_string(),
            status: "failed".to_string(),
            cache_hit: false,
            error: Some("Synthetic provider timeout (fixture only).".to_string()),
            summary: "Failed synthetic task used to exercise error state.".to_string(),
        },
    ];
    SemanticFixture {
        fixture: true,
        warning: "Synthetic development fixture — not real findings and not derived from your history.".to_string(),
        job_id: "fixture-job-001".to_string(),
        mode: mode.to_string(),
        spending_limit_usd,
        estimated_cost_usd: 0.0001,
        tasks,
        findings: vec![
            FixtureFinding {
                title: "Synthetic fixture: repeated context retrieval candidate".to_string(),
                summary: "Fixture-only example finding. It demonstrates the completed result layout and must not be read as a production insight.".to_string(),
                classification: "inferred".to_string(),
                evidence_task_keys: vec!["fixture-task-001".to_string(), "fixture-task-002".to_string()],
            },
            FixtureFinding {
                title: "Synthetic fixture: recurring environment issue candidate".to_string(),
                summary: "Fixture-only example finding with a failed and skipped task to demonstrate partial completion.".to_string(),
                classification: "observed".to_string(),
                evidence_task_keys: vec!["fixture-task-003".to_string(), "fixture-task-004".to_string()],
            },
        ],
    }
}
