use std::collections::HashMap;

use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension, ToSql};
use serde::Serialize;

use crate::date_range::DateRange;

#[derive(Debug, Serialize)]
pub struct SourceStatus {
    pub name: String,
    pub display_name: String,
    pub root_path: String,
    pub detected: bool,
    pub last_scanned_at: Option<String>,
    /// False when the user switched this source off.
    pub enabled: bool,
    /// Indexed sessions, including those of a switched-off source.
    pub sessions: i64,
}

#[derive(Debug, Serialize)]
pub struct AppStatus {
    pub version: String,
    pub db_path: String,
    pub fireworks_configured: bool,
    pub sources: Vec<SourceStatus>,
    pub total_sessions: i64,
    pub total_projects: i64,
    pub total_events: i64,
}

#[derive(Debug, Serialize)]
pub struct OverviewResponse {
    pub total_sessions: i64,
    pub total_projects: i64,
    pub total_models: i64,
    pub total_input_tokens: i64,
    pub total_output_tokens: i64,
    pub total_cache_read_tokens: i64,
    pub total_cache_write_tokens: i64,
    pub total_tool_calls: i64,
    pub total_corrections: i64,
    pub total_errors: i64,
    pub estimated_cost_usd: f64,
    pub sessions_without_model_usage: i64,
    pub sessions_zero_token: i64,
    pub token_telemetry_coverage: f64,
    pub pricing_source: String,
    pub pricing_version: String,
    pub token_pricing_coverage: f64,
    pub unknown_model_tokens: i64,
    pub daily_usage: Vec<DailyUsagePoint>,
    pub top_models: Vec<ModelBreakdown>,
    pub top_projects: Vec<ProjectBreakdown>,
    pub top_tools: Vec<ToolBreakdown>,
    pub range_kind: String,
    pub range_from: Option<String>,
    pub range_to: Option<String>,
    pub comparison: Option<PeriodComparison>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct PeriodMetrics {
    pub sessions: f64,
    pub active_projects: f64,
    pub models_used: f64,
    pub tool_calls: f64,
    pub tokens: f64,
    pub estimated_cost_usd: f64,
    pub corrections: f64,
    pub errors: f64,
    pub avg_tokens_per_session: f64,
    pub tool_calls_per_session: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct MetricChange {
    pub key: String,
    pub label: String,
    pub unit: String,
    pub current: f64,
    pub previous: f64,
    pub absolute_change: f64,
    pub relative_change_percent: Option<f64>,
    pub baseline_available: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct PeriodComparison {
    pub label: String,
    pub from: Option<String>,
    pub to: Option<String>,
    pub current: PeriodMetrics,
    pub previous: PeriodMetrics,
    pub changes: Vec<MetricChange>,
}

#[derive(Debug, Serialize)]
pub struct DailyUsagePoint {
    pub day: String,
    /// Agent the usage came from.
    pub source: String,
    pub model: String,
    pub tokens: i64,
    pub cost_usd: f64,
    /// Cache reads and writes. For some agents, most of all tokens.
    pub cache_tokens: i64,
}

#[derive(Debug, Serialize)]
pub struct ModelBreakdown {
    pub model: String,
    pub model_family: String,
    pub sessions: i64,
    pub turns: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub estimated_cost_usd: f64,
    pub pricing_status: String,
}

pub fn model_family(name: &str) -> &'static str {
    let m = name.to_lowercase();
    if ["claude", "opus", "sonnet", "haiku", "fable"]
        .iter()
        .any(|k| m.contains(k))
    {
        "claude"
    } else if ["gemini", "hydrogen", "neon"].iter().any(|k| m.contains(k)) {
        "gemini"
    } else if ["gpt", "codex", "o1", "o3", "o4"]
        .iter()
        .any(|k| m.contains(k))
    {
        "openai"
    } else if m.contains("deepseek") {
        "deepseek"
    } else if [
        "minimax",
        "qwen",
        "llama",
        "kimi",
        "mistral",
        "openrouter",
        "space-bunny",
        "muse",
        "beam",
        "auto",
    ]
    .iter()
    .any(|k| m.contains(k))
    {
        "open"
    } else {
        "other"
    }
}

#[derive(Debug, Serialize)]
pub struct ProjectBreakdown {
    pub id: i64,
    pub name: String,
    pub root_path: String,
    pub primary_language: Option<String>,
    pub has_agents_md: bool,
    pub has_claude_md: bool,
    pub sessions: i64,
    pub total_tokens: i64,
    pub estimated_cost_usd: f64,
    pub corrections: i64,
    pub errors: i64,
    pub last_active: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ToolBreakdown {
    pub tool_name: String,
    pub calls: i64,
    pub errors: i64,
}

#[derive(Debug, Serialize)]
pub struct SessionListItem {
    pub id: String,
    pub source_name: String,
    pub project_name: Option<String>,
    pub title: Option<String>,
    pub primary_model: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub message_count: i64,
    pub tool_call_count: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub estimated_cost_usd: f64,
    /// Some tokens are of a model without a known price.
    pub unpriced: bool,
    pub correction_signals: i64,
    pub error_signals: i64,
    pub parent_session_id: Option<String>,
    /// "subagent", "fork", or "thread" for a later session of the same thread.
    pub parent_kind: Option<String>,
    /// Number of subagents and later sessions of the thread.
    pub child_count: i64,
    /// How many of these are later sessions of the thread.
    pub continued_count: i64,
}

/// Which sessions a list shows. The default is all of them.
#[derive(Debug, Default, Clone)]
pub struct SessionScope<'a> {
    pub source: Option<&'a str>,
    pub project_id: Option<i64>,
    pub quality: Option<&'a str>,
    /// Inclusive UTC days of `sessions.started_at`.
    pub from: Option<&'a str>,
    pub to: Option<&'a str>,
    pub text: Option<&'a str>,
    pub sort: Option<&'a str>,
    /// Leave out subagents and later sessions whose parent is in the same list.
    pub nest: bool,
    /// Only the subagents and later sessions of this session, oldest first.
    pub parent: Option<&'a str>,
}

#[derive(Debug, Serialize)]
pub struct EventItem {
    pub id: i64,
    pub seq: i64,
    pub timestamp: Option<String>,
    pub role: String,
    pub event_type: String,
    pub model: Option<String>,
    pub content: Option<String>,
    pub tool_name: Option<String>,
    pub is_error: bool,
    pub input_tokens: i64,
    pub output_tokens: i64,
    /// `content` is the start of a longer text of `full_len` characters.
    pub is_cut: bool,
    pub full_len: Option<i64>,
    /// The same id is on a tool call and on its result.
    pub tool_call_id: Option<String>,
    /// The file that a call changes, when `content` ends before its name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_path: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SessionRef {
    pub id: String,
    pub source_name: String,
    pub title: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct SessionDetail {
    pub session: SessionListItem,
    pub cwd: Option<String>,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub git_branch: Option<String>,
    pub git_commit: Option<String>,
    /// "logged" by the agent, "observed" by Palinex during a scan, or from "t3_code".
    pub git_source: Option<String>,
    pub parent: Option<SessionRef>,
    pub children: Vec<SessionListItem>,
    pub events: Vec<EventItem>,
    /// Results after this page of calls on this page.
    pub later_results: Vec<EventItem>,
    pub event_total: i64,
    pub event_offset: i64,
    pub event_limit: i64,
    pub has_more_events: bool,
}

#[derive(Debug, Serialize)]
pub struct SearchHit {
    pub session_id: String,
    pub session_title: Option<String>,
    pub source_name: String,
    pub seq: i64,
    pub role: String,
    pub tool_name: Option<String>,
    pub snippet: String,
}

/// One session in the unified Work search. A session appears once, with the
/// best matching message and a count of all matches.
#[derive(Debug, Serialize)]
pub struct WorkSessionHit {
    pub session_id: String,
    pub session_title: Option<String>,
    pub source_name: String,
    pub project_id: Option<i64>,
    pub project_name: Option<String>,
    pub primary_model: Option<String>,
    pub started_at: Option<String>,
    pub seq: Option<i64>,
    pub role: Option<String>,
    pub tool_name: Option<String>,
    pub snippet: String,
    pub matches: i64,
}

fn normalize_day(value: Option<&str>) -> Option<String> {
    let trimmed = value?.trim();
    if trimmed.len() != 10 {
        return None;
    }
    let bytes = trimmed.as_bytes();
    for (idx, b) in bytes.iter().enumerate() {
        let ok = if idx == 4 || idx == 7 {
            *b == b'-'
        } else {
            b.is_ascii_digit()
        };
        if !ok {
            return None;
        }
    }
    Some(trimmed.to_string())
}

#[derive(Debug, Clone, Serialize)]
pub struct HourlyUsagePoint {
    /// Start of the hour, UTC.
    pub hour: String,
    /// Agent the usage came from.
    pub source: String,
    pub model: String,
    pub tokens: i64,
    pub cost_usd: f64,
    /// Cache reads and writes. For some agents, most of all tokens.
    pub cache_tokens: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct HourlyUsage {
    pub rows: Vec<HourlyUsagePoint>,
    /// First day included, when a long range was shortened.
    pub shortened_to: Option<String>,
    /// Tokens in the period that carry no time of day.
    pub untimed_tokens: i64,
    /// Start and end hour of the rolling 24 hour window, UTC, when the range
    /// is `24h`. The UI charts every hour between them, including empty ones.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_to: Option<String>,
}

/// One name for the same action in different agents. Planning and status
/// tools return `None`: they are the agent's bookkeeping, not work.
fn canonical_tool_name(raw: &str) -> Option<String> {
    let lower = raw.trim().to_ascii_lowercase();
    let bookkeeping = [
        "update_plan",
        "todowrite",
        "todo_write",
        "read_board",
        "wrap_up",
    ];
    if bookkeeping.iter().any(|b| lower.ends_with(b)) {
        return None;
    }
    let name = match lower.as_str() {
        "read" | "read_file" | "view_file" | "view" | "open_file" | "readfile" => "Read",
        "edit"
        | "edit_file"
        | "multiedit"
        | "str_replace"
        | "str_replace_editor"
        | "replace_file_content"
        | "multi_replace_file_content"
        | "search_replace"
        | "apply_patch"
        | "replace" => "Edit",
        "write" | "write_file" | "create_file" | "write_to_file" => "Write",
        "bash" | "shell" | "run_command" | "shell_command" | "exec_command" | "powershell"
        | "pwsh" | "run_shell_command" | "run_terminal_cmd" | "run_in_terminal" | "terminal" => {
            "Shell"
        }
        "grep" | "grep_search" | "search_file_content" | "codebase_search" => "Search",
        "glob" | "list_dir" | "list_directory" | "find_by_name" | "file_search" | "ls" => {
            "List files"
        }
        _ => return Some(raw.trim().to_string()),
    };
    Some(name.to_string())
}

/// Longest period charted by the hour.
const MAX_HOURLY_DAYS: i64 = 31;

/// Usage per hour and model, from the time of each recorded response. Only
/// days are stored in `model_usage`, so this reads events.
pub fn get_hourly_usage(conn: &Connection, range: &DateRange) -> Result<HourlyUsage> {
    let last_day: Option<String> = conn.query_row(
        "SELECT MAX(day) FROM model_usage WHERE ?1 IS NULL OR day <= ?1",
        params![range.to],
        |r| r.get(0),
    )?;
    let earliest = last_day
        .as_deref()
        .and_then(|d| chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok())
        .map(|d| (d - chrono::Duration::days(MAX_HOURLY_DAYS - 1)).to_string());
    let shortened = match (&range.from, &earliest) {
        (Some(from), Some(limit)) => from < limit,
        (None, Some(_)) => true,
        _ => false,
    };
    let from = if shortened {
        earliest
    } else {
        range.from.clone()
    };
    let mut stmt = conn.prepare(
        "SELECT substr(e.timestamp, 1, 13), COALESCE(e.model, s.primary_model, 'unknown'),
                e.input_tokens, e.output_tokens, e.cache_read_tokens, e.cache_write_tokens,
                e.cache_write_1h_tokens, e.cost_usd, s.source_name
         FROM events e JOIN sessions s ON s.id = e.session_id
         WHERE (e.input_tokens + e.output_tokens + e.cache_read_tokens + e.cache_write_tokens) > 0
           AND length(e.timestamp) >= 13
           AND e.timestamp >= '2020-01-01'
           AND (?1 IS NULL OR e.timestamp >= ?1)
           AND (?2 IS NULL OR substr(e.timestamp, 1, 10) <= ?2)",
    )?;
    let mut totals: std::collections::BTreeMap<(String, String, String), (i64, f64, i64)> =
        Default::default();
    let mut rows = stmt.query(params![from, range.to])?;
    while let Some(r) = rows.next()? {
        let raw: String = r.get(1)?;
        let model = crate::adapters::normalize_model_name(&raw).unwrap_or(raw);
        if model == "<synthetic>" {
            continue;
        }
        let (input, output): (i64, i64) = (r.get(2)?, r.get(3)?);
        let cost = match r.get::<_, Option<f64>>(7)? {
            Some(cost) => cost,
            None => crate::rates::table()
                .cost(&crate::rates::Usage {
                    model: &model,
                    input,
                    output,
                    cache_read: r.get(4)?,
                    cache_write: r.get(5)?,
                    cache_write_1h: r.get(6)?,
                    ..Default::default()
                })
                .unwrap_or(0.0),
        };
        let cached: i64 = r.get::<_, i64>(4)? + r.get::<_, i64>(5)?;
        let hour: String = r.get(0)?;
        let total = totals
            .entry((hour.replace(' ', "T") + ":00:00Z", r.get(8)?, model))
            .or_default();
        total.0 += input + output;
        total.1 += cost;
        total.2 += cached;
    }
    let daily_tokens: i64 = conn.query_row(
        "SELECT COALESCE(SUM(input_tokens + output_tokens), 0) FROM model_usage
         WHERE model != '<synthetic>' AND day >= '2020-01-01'
           AND (?1 IS NULL OR day >= ?1) AND (?2 IS NULL OR day <= ?2)",
        params![from, range.to],
        |r| r.get(0),
    )?;
    let timed: i64 = totals.values().map(|t| t.0).sum();
    let (window_from, window_to) = if range.kind == "24h" {
        let since = crate::window::since();
        let start = format!("{}:00:00Z", &since[..13]);
        let end = format!("{}:00:00Z", Utc::now().format("%Y-%m-%dT%H"));
        (Some(start), Some(end))
    } else {
        (None, None)
    };
    Ok(HourlyUsage {
        rows: totals
            .into_iter()
            .map(
                |((hour, source, model), (tokens, cost_usd, cache_tokens))| HourlyUsagePoint {
                    hour,
                    source,
                    model,
                    tokens,
                    cost_usd,
                    cache_tokens,
                },
            )
            .collect(),
        shortened_to: from.filter(|_| shortened),
        untimed_tokens: (daily_tokens - timed).max(0),
        window_from,
        window_to,
    })
}

pub fn get_status(
    conn: &Connection,
    db_path: &str,
    fireworks_configured: bool,
) -> Result<AppStatus> {
    let mut stmt = conn.prepare(
        "SELECT name, root_path, detected, last_scanned_at, enabled,
                    (SELECT COUNT(*) FROM main.sessions ms WHERE ms.source_name = sources.name)
             FROM sources ORDER BY name",
    )?;
    let sources = stmt
        .query_map([], |row| {
            let name: String = row.get(0)?;
            Ok(SourceStatus {
                display_name: crate::discovery::display_name_for(&name),
                name,
                root_path: row.get(1)?,
                detected: row.get::<_, i64>(2)? != 0,
                last_scanned_at: row.get(3)?,
                enabled: row.get::<_, i64>(4)? != 0,
                sessions: row.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let total_sessions: i64 = conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?;
    let total_projects: i64 = conn.query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))?;
    let total_events: i64 = conn.query_row("SELECT COUNT(*) FROM events", [], |r| r.get(0))?;

    Ok(AppStatus {
        version: env!("CARGO_PKG_VERSION").to_string(),
        db_path: db_path.to_string(),
        fireworks_configured,
        sources,
        total_sessions,
        total_projects,
        total_events,
    })
}

#[allow(dead_code)]
pub fn get_overview(conn: &Connection) -> Result<OverviewResponse> {
    get_overview_range(conn, None, None)
}

pub fn compute_period_metrics(conn: &Connection, range: &DateRange) -> Result<PeriodMetrics> {
    let (sessions, tool_calls, corrections, errors, active_projects) = conn.query_row(
        "SELECT
            COUNT(*),
            COALESCE(SUM(s.tool_call_count), 0),
            COALESCE(SUM(s.correction_signals), 0),
            COALESCE(SUM(s.error_signals), 0),
            COUNT(DISTINCT CASE WHEN s.project_id IS NOT NULL THEN COALESCE(pi.canonical_project_id, s.project_id) END)
         FROM sessions s
         LEFT JOIN project_identity pi ON pi.project_id = s.project_id
         WHERE (?1 IS NULL OR substr(s.started_at, 1, 10) >= ?1)
           AND (?2 IS NULL OR substr(s.started_at, 1, 10) <= ?2)",
        params![range.from, range.to],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        },
    )?;
    let (tokens, cost, models_used): (i64, f64, i64) = conn.query_row(
        "SELECT
            COALESCE(SUM(mu.input_tokens + mu.output_tokens), 0),
            COALESCE(SUM(mu.estimated_cost_usd), 0.0),
            COUNT(DISTINCT CASE WHEN mu.model IS NOT NULL AND mu.model != '' AND mu.model != 'unknown' AND mu.model != '<synthetic>' THEN mu.model END)
         FROM model_usage mu
         WHERE mu.day >= '2020-01-01'
           AND mu.model != '<synthetic>'
           AND (?1 IS NULL OR mu.day >= ?1)
           AND (?2 IS NULL OR mu.day <= ?2)",
        params![range.from, range.to],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let sessions_f = sessions as f64;
    let tokens_f = tokens as f64;
    let tool_calls_f = tool_calls as f64;
    Ok(PeriodMetrics {
        sessions: sessions_f,
        active_projects: active_projects as f64,
        models_used: models_used as f64,
        tool_calls: tool_calls_f,
        tokens: tokens_f,
        estimated_cost_usd: cost,
        corrections: corrections as f64,
        errors: errors as f64,
        avg_tokens_per_session: if sessions_f > 0.0 {
            tokens_f / sessions_f
        } else {
            0.0
        },
        tool_calls_per_session: if sessions_f > 0.0 {
            tool_calls_f / sessions_f
        } else {
            0.0
        },
    })
}

fn build_comparison(
    conn: &Connection,
    current_range: &DateRange,
    previous_range: &DateRange,
    label: &str,
) -> Result<PeriodComparison> {
    let current = compute_period_metrics(conn, current_range)?;
    let previous = compute_period_metrics(conn, previous_range)?;
    let make = |key: &str, label: &str, unit: &str, cur: f64, prev: f64| -> MetricChange {
        let absolute_change = cur - prev;
        let relative_change_percent = if prev != 0.0 {
            Some(absolute_change / prev * 100.0)
        } else {
            None
        };
        MetricChange {
            key: key.to_string(),
            label: label.to_string(),
            unit: unit.to_string(),
            current: cur,
            previous: prev,
            absolute_change,
            relative_change_percent,
            baseline_available: prev != 0.0,
        }
    };
    let changes = vec![
        make(
            "sessions",
            "Sessions",
            "count",
            current.sessions,
            previous.sessions,
        ),
        make(
            "active_projects",
            "Active projects",
            "count",
            current.active_projects,
            previous.active_projects,
        ),
        make(
            "models_used",
            "Models used",
            "count",
            current.models_used,
            previous.models_used,
        ),
        make(
            "tool_calls",
            "Tool calls",
            "count",
            current.tool_calls,
            previous.tool_calls,
        ),
        make(
            "tokens",
            "Tokens",
            "tokens",
            current.tokens,
            previous.tokens,
        ),
        make(
            "estimated_cost_usd",
            "Est. cost",
            "usd",
            current.estimated_cost_usd,
            previous.estimated_cost_usd,
        ),
        make(
            "corrections",
            "Correction signals",
            "count",
            current.corrections,
            previous.corrections,
        ),
        make(
            "errors",
            "Error signals",
            "count",
            current.errors,
            previous.errors,
        ),
        make(
            "avg_tokens_per_session",
            "Avg tokens / session",
            "tokens",
            current.avg_tokens_per_session,
            previous.avg_tokens_per_session,
        ),
        make(
            "tool_calls_per_session",
            "Tool calls / session",
            "ratio",
            current.tool_calls_per_session,
            previous.tool_calls_per_session,
        ),
    ];
    Ok(PeriodComparison {
        label: label.to_string(),
        from: previous_range.from.clone(),
        to: previous_range.to.clone(),
        current,
        previous,
        changes,
    })
}

/// Overview analytics with optional inclusive YYYY-MM-DD date bounds.
///
/// When a range is supplied, session-derived metrics are scoped to sessions
/// started in that period while token/cost/model metrics use `model_usage.day`
/// (actual recorded usage during the period). Model breakdowns are aggregated
/// from `model_usage`, where each row is keyed by (session_id, model, day).
pub fn get_overview_range(
    conn: &Connection,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<OverviewResponse> {
    let range = DateRange::from_strs(from, to);
    get_overview_for_range(conn, &range, "none")
}

pub fn get_overview_with_options(
    conn: &Connection,
    range: &DateRange,
    compare_mode: &str,
) -> Result<OverviewResponse> {
    get_overview_for_range(conn, range, compare_mode)
}

fn get_overview_for_range(
    conn: &Connection,
    range: &DateRange,
    compare_mode: &str,
) -> Result<OverviewResponse> {
    let from = range.from.clone();
    let to = range.to.clone();
    let range_active = from.is_some() || to.is_some();

    let metrics = compute_period_metrics(conn, range)?;
    let total_sessions = metrics.sessions as i64;
    let total_tool_calls = metrics.tool_calls as i64;
    let total_corrections = metrics.corrections as i64;
    let total_errors = metrics.errors as i64;
    let estimated_cost_usd = metrics.estimated_cost_usd;

    let (
        total_input_tokens,
        total_output_tokens,
        total_cache_read_tokens,
        total_cache_write_tokens,
        priced_tokens,
        unknown_model_tokens,
    ): (i64, i64, i64, i64, i64, i64) = conn.query_row(
        "SELECT
            COALESCE(SUM(mu.input_tokens), 0),
            COALESCE(SUM(mu.output_tokens), 0),
            COALESCE(SUM(mu.cache_read_tokens), 0),
            COALESCE(SUM(mu.cache_write_tokens), 0),
            COALESCE(SUM(CASE WHEN COALESCE(mu.pricing_coverage, 1.0) > 0
                THEN mu.input_tokens + mu.output_tokens + mu.cache_read_tokens + mu.cache_write_tokens
                ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN COALESCE(mu.pricing_coverage, 1.0) <= 0
                THEN mu.input_tokens + mu.output_tokens + mu.cache_read_tokens + mu.cache_write_tokens
                ELSE 0 END), 0)
         FROM model_usage mu
         WHERE mu.day >= '2020-01-01'
           AND mu.model != '<synthetic>'
           AND (?1 IS NULL OR mu.day >= ?1)
           AND (?2 IS NULL OR mu.day <= ?2)",
        params![from, to],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?, r.get::<_, i64>(5)?)),
    )?;
    let total_billable_tokens = total_input_tokens
        + total_output_tokens
        + total_cache_read_tokens
        + total_cache_write_tokens;
    let token_pricing_coverage = if total_billable_tokens > 0 {
        priced_tokens as f64 / total_billable_tokens as f64
    } else {
        1.0
    };
    let (sessions_zero_token, sessions_without_model_usage) = conn.query_row(
        "SELECT
            COALESCE(SUM(CASE WHEN (s.input_tokens + s.output_tokens + s.cache_read_tokens + s.cache_write_tokens) = 0 THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN NOT EXISTS (SELECT 1 FROM model_usage mu WHERE mu.session_id = s.id) THEN 1 ELSE 0 END), 0)
         FROM sessions s
         WHERE (?1 IS NULL OR substr(s.started_at, 1, 10) >= ?1)
           AND (?2 IS NULL OR substr(s.started_at, 1, 10) <= ?2)",
        params![from, to],
        |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
    )?;
    let token_telemetry_coverage = if total_sessions > 0 {
        (total_sessions - sessions_zero_token) as f64 / total_sessions as f64
    } else {
        0.0
    };

    let total_projects: i64 = if range_active {
        metrics.active_projects as i64
    } else {
        conn.query_row(
            "SELECT COUNT(DISTINCT COALESCE(pi.canonical_project_id, p.id))
             FROM projects p
             LEFT JOIN project_identity pi ON pi.project_id = p.id",
            [],
            |r| r.get(0),
        )?
    };

    let total_models: i64 = metrics.models_used as i64;

    // Complete daily coverage for the requested period; no arbitrary row cap.
    // `tokens` is input_tokens + output_tokens, matching the summary token cards.
    // Cache-read tokens are reported separately in model breakdowns.
    let mut daily_stmt = conn.prepare(
        "SELECT mu.day, mu.model, SUM(mu.input_tokens + mu.output_tokens),
                SUM(mu.estimated_cost_usd), SUM(mu.cache_read_tokens + mu.cache_write_tokens),
                COALESCE(s.source_name, 'unknown') AS source
         FROM model_usage mu LEFT JOIN sessions s ON s.id = mu.session_id
         WHERE mu.day >= '2020-01-01'
           AND mu.model != '<synthetic>'
           AND (?1 IS NULL OR mu.day >= ?1)
           AND (?2 IS NULL OR mu.day <= ?2)
         GROUP BY mu.day, mu.model, source
         ORDER BY mu.day ASC, mu.model ASC, source ASC",
    )?;
    let daily_usage = daily_stmt
        .query_map(params![from, to], |r| {
            Ok(DailyUsagePoint {
                day: r.get(0)?,
                model: r.get(1)?,
                tokens: r.get(2)?,
                cost_usd: r.get(3)?,
                cache_tokens: r.get(4)?,
                source: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    // Model-level usage comes from model_usage so multiple models in one
    // session are attributed to the correct model and days are not double counted.
    // All indexed models are returned (no top-N truncation) for cumulative inspection.
    let mut model_stmt = conn.prepare(
        "SELECT
            mu.model AS model,
            COUNT(DISTINCT mu.session_id) AS sessions,
            COALESCE(SUM(mu.turns), 0),
            COALESCE(SUM(mu.input_tokens), 0),
            COALESCE(SUM(mu.output_tokens), 0),
            COALESCE(SUM(mu.cache_read_tokens), 0),
            COALESCE(SUM(mu.cache_write_tokens), 0),
            COALESCE(SUM(mu.estimated_cost_usd), 0.0),
            CASE WHEN SUM(CASE WHEN COALESCE(mu.pricing_status, 'estimated') = 'unknown_model' THEN 1 ELSE 0 END) > 0
                 THEN 'includes_unknown_model'
                 ELSE 'estimated' END
         FROM model_usage mu
         WHERE mu.model != '<synthetic>'
           AND mu.day >= '2020-01-01'
           AND (?1 IS NULL OR mu.day >= ?1)
           AND (?2 IS NULL OR mu.day <= ?2)
         GROUP BY mu.model
         ORDER BY SUM(mu.estimated_cost_usd) DESC, COUNT(DISTINCT mu.session_id) DESC, mu.model ASC",
    )?;
    let top_models = model_stmt
        .query_map(params![from, to], |r| {
            let model: String = r.get(0)?;
            Ok(ModelBreakdown {
                model_family: model_family(&model).to_string(),
                model,
                sessions: r.get(1)?,
                turns: r.get(2)?,
                input_tokens: r.get(3)?,
                output_tokens: r.get(4)?,
                cache_read_tokens: r.get(5)?,
                cache_write_tokens: r.get(6)?,
                estimated_cost_usd: r.get(7)?,
                pricing_status: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let top_projects = list_projects_range(conn, 20, from.as_deref(), to.as_deref())?;

    let mut tool_stmt = conn.prepare(
        "SELECT tc.tool_name, COUNT(*) AS calls, COALESCE(SUM(tc.is_error), 0) AS errs
         FROM tool_calls tc
         LEFT JOIN sessions s ON s.id = tc.session_id
         WHERE (?1 IS NULL OR substr(COALESCE(tc.timestamp, s.started_at), 1, 10) >= ?1)
           AND (?2 IS NULL OR substr(COALESCE(tc.timestamp, s.started_at), 1, 10) <= ?2)
         GROUP BY tc.tool_name
         ORDER BY calls DESC, tc.tool_name ASC",
    )?;
    let raw_tools: Vec<ToolBreakdown> = tool_stmt
        .query_map(params![from, to], |r| {
            Ok(ToolBreakdown {
                tool_name: r.get(0)?,
                calls: r.get(1)?,
                errors: r.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut by_tool: std::collections::HashMap<String, (i64, i64)> = Default::default();
    for tool in raw_tools {
        if let Some(name) = canonical_tool_name(&tool.tool_name) {
            let total = by_tool.entry(name).or_default();
            total.0 += tool.calls;
            total.1 += tool.errors;
        }
    }
    let mut top_tools: Vec<ToolBreakdown> = by_tool
        .into_iter()
        .map(|(tool_name, (calls, errors))| ToolBreakdown {
            tool_name,
            calls,
            errors,
        })
        .collect();
    top_tools.sort_by(|a, b| {
        b.calls
            .cmp(&a.calls)
            .then_with(|| a.tool_name.cmp(&b.tool_name))
    });
    top_tools.truncate(15);

    let comparison = {
        let today = Utc::now().date_naive();
        range.comparison(compare_mode, today).and_then(|prev| {
            let label = match compare_mode.trim().to_lowercase().as_str() {
                "previous_month" | "month" => "Previous month",
                "previous_year" | "year" => "Previous year",
                _ if range.is_empty() => "Previous month",
                _ => "Previous equivalent period",
            };
            build_comparison(conn, range, &prev, label).ok()
        })
    };

    Ok(OverviewResponse {
        total_sessions,
        total_projects,
        total_models,
        total_input_tokens,
        total_output_tokens,
        total_cache_read_tokens,
        total_cache_write_tokens,
        total_tool_calls,
        total_corrections,
        total_errors,
        estimated_cost_usd,
        sessions_without_model_usage,
        sessions_zero_token,
        token_telemetry_coverage,
        pricing_source: crate::pricing::PRICING_SOURCE.to_string(),
        pricing_version: crate::pricing::PRICING_VERSION.to_string(),
        token_pricing_coverage,
        unknown_model_tokens,
        daily_usage,
        top_models,
        top_projects,
        top_tools,
        range_kind: range.kind.clone(),
        range_from: from,
        range_to: to,
        comparison,
    })
}

pub fn list_projects(conn: &Connection, limit: i64) -> Result<Vec<ProjectBreakdown>> {
    list_projects_range(conn, limit, None, None)
}

pub fn list_projects_range(
    conn: &Connection,
    limit: i64,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<Vec<ProjectBreakdown>> {
    let from = normalize_day(from);
    let to = normalize_day(to);
    let mut stmt = conn.prepare(
        "SELECT
            cp.id, cp.name, cp.root_path, cp.primary_language, cp.has_agents_md, cp.has_claude_md,
            COUNT(DISTINCT s.id) AS sessions,
            COALESCE(SUM(s.input_tokens + s.output_tokens + s.cache_read_tokens + s.cache_write_tokens), 0) AS toks,
            COALESCE(SUM(s.estimated_cost_usd), 0.0) AS cost,
            COALESCE(SUM(s.correction_signals), 0) AS corr,
            COALESCE(SUM(s.error_signals), 0) AS errs,
            MAX(COALESCE(s.ended_at, s.started_at)) AS last_active
         FROM projects p
         LEFT JOIN project_identity pi ON pi.project_id = p.id
         JOIN projects cp ON cp.id = COALESCE(pi.canonical_project_id, p.id)
         LEFT JOIN sessions s ON s.project_id = p.id
           AND (?1 IS NULL OR substr(s.started_at, 1, 10) >= ?1)
           AND (?2 IS NULL OR substr(s.started_at, 1, 10) <= ?2)
         GROUP BY cp.id
         HAVING (?1 IS NULL AND ?2 IS NULL) OR COUNT(s.id) > 0
         ORDER BY cost DESC, sessions DESC
         LIMIT ?3",
    )?;
    let rows = stmt
        .query_map(params![from, to, limit], |r| {
            Ok(ProjectBreakdown {
                id: r.get(0)?,
                name: r.get(1)?,
                root_path: r.get(2)?,
                primary_language: r.get(3)?,
                has_agents_md: r.get::<_, i64>(4)? != 0,
                has_claude_md: r.get::<_, i64>(5)? != 0,
                sessions: r.get(6)?,
                total_tokens: r.get(7)?,
                estimated_cost_usd: r.get(8)?,
                corrections: r.get(9)?,
                errors: r.get(10)?,
                last_active: r.get(11)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Fetch a page of sessions plus a flag indicating whether another page exists.
/// The query asks for `limit + 1` rows and returns only `limit` rows.
pub fn list_sessions_page(
    conn: &Connection,
    source: Option<&str>,
    project_id: Option<i64>,
    limit: i64,
    offset: i64,
) -> Result<(Vec<SessionListItem>, bool)> {
    list_sessions_page_filtered(conn, source, project_id, None, limit, offset)
}

pub fn list_sessions_page_filtered(
    conn: &Connection,
    source: Option<&str>,
    project_id: Option<i64>,
    quality: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<(Vec<SessionListItem>, bool)> {
    let scope = SessionScope {
        source,
        project_id,
        quality,
        ..Default::default()
    };
    list_sessions_page_scoped(conn, &scope, limit, offset)
}

/// Columns of a `SessionListItem`, for `sessions s` and its project `p`.
const SESSION_COLUMNS: &str = "s.id, s.source_name, p.name, s.title, s.primary_model, \
     s.started_at, s.ended_at, s.message_count, s.tool_call_count, s.input_tokens, \
     s.output_tokens, s.estimated_cost_usd, \
     EXISTS (SELECT 1 FROM model_usage mu WHERE mu.session_id = s.id \
        AND mu.pricing_status = 'unknown_model' \
        AND mu.input_tokens + mu.output_tokens + mu.cache_read_tokens + mu.cache_write_tokens > 0), \
     s.correction_signals, s.error_signals, s.parent_session_id, s.parent_kind, \
     (SELECT COUNT(*) FROM sessions c \
      WHERE c.parent_session_id = s.id AND c.parent_kind IN ('subagent', 'thread')), \
     (SELECT COUNT(*) FROM sessions c \
      WHERE c.parent_session_id = s.id AND c.parent_kind = 'thread')";

fn read_session(r: &rusqlite::Row<'_>) -> rusqlite::Result<SessionListItem> {
    Ok(SessionListItem {
        id: r.get(0)?,
        source_name: r.get(1)?,
        project_name: r.get(2)?,
        title: r.get(3)?,
        primary_model: r.get(4)?,
        started_at: r.get(5)?,
        ended_at: r.get(6)?,
        message_count: r.get(7)?,
        tool_call_count: r.get(8)?,
        input_tokens: r.get(9)?,
        output_tokens: r.get(10)?,
        estimated_cost_usd: r.get(11)?,
        unpriced: r.get(12)?,
        correction_signals: r.get(13)?,
        error_signals: r.get(14)?,
        parent_session_id: r.get(15)?,
        parent_kind: r.get(16)?,
        child_count: r.get(17)?,
        continued_count: r.get(18)?,
    })
}

/// Session that holds an event, so an evidence reference can be opened.
pub fn session_of_event(conn: &Connection, event_id: i64) -> Result<Option<(String, i64)>> {
    match conn.query_row(
        "SELECT session_id, seq FROM events WHERE id = ?1",
        params![event_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ) {
        Ok(found) => Ok(Some(found)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Fetch a page of the sessions in a scope.
pub fn list_sessions_page_scoped(
    conn: &Connection,
    scope: &SessionScope<'_>,
    limit: i64,
    offset: i64,
) -> Result<(Vec<SessionListItem>, bool)> {
    let limit = limit.max(1);
    let offset = offset.max(0);
    let fetch_limit = limit.saturating_add(1);
    let from_day = normalize_day(scope.from);
    let to_day = normalize_day(scope.to);
    let quality_clause = match scope.quality.unwrap_or("").trim().to_lowercase().as_str() {
        "unassociated" => " AND s.project_id IS NULL",
        "missing_timestamps" => " AND (s.started_at IS NULL OR s.started_at = '')",
        "unknown_model" => " AND (s.primary_model IS NULL OR s.primary_model = '' OR s.primary_model = 'unknown' OR s.primary_model = '<synthetic>')",
        "zero_tokens" => " AND (s.input_tokens + s.output_tokens + s.cache_read_tokens + s.cache_write_tokens) = 0",
        "missing_tool_telemetry" => " AND s.tool_call_count = 0 AND NOT EXISTS (SELECT 1 FROM tool_calls tc WHERE tc.session_id = s.id)",
        "no_model_usage" => " AND NOT EXISTS (SELECT 1 FROM model_usage mu WHERE mu.session_id = s.id)",
        "inferred_project" => " AND s.project_provenance = 'inferred_tool_paths'",
        "explicit_project" => " AND s.project_provenance = 'explicit_cwd'",
        _ => "",
    };
    let nest_clause = if scope.nest {
        " AND NOT (COALESCE(s.parent_kind, '') IN ('subagent', 'thread') AND EXISTS (
             SELECT 1 FROM sessions up
             WHERE up.id = s.parent_session_id AND up.project_id IS s.project_id
               AND (?1 IS NULL OR up.source_name = ?1)
               AND (?3 IS NULL OR substr(up.started_at,1,10) >= ?3)
               AND (?4 IS NULL OR substr(up.started_at,1,10) <= ?4)))"
    } else {
        ""
    };
    let order = match scope.sort.unwrap_or("") {
        _ if scope.parent.is_some() => "COALESCE(s.started_at, '') ASC,",
        "cost" => "s.estimated_cost_usd DESC,",
        "errors" => "s.error_signals DESC,",
        "corrections" => "s.correction_signals DESC,",
        "tokens" => "(s.input_tokens + s.output_tokens) DESC,",
        _ => "",
    };
    let text = scope
        .text
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_lowercase);
    let sql = format!(
        "SELECT {SESSION_COLUMNS}
         FROM sessions s
         LEFT JOIN project_identity pi ON pi.project_id = s.project_id
         LEFT JOIN projects p ON p.id = COALESCE(pi.canonical_project_id, s.project_id)
         WHERE (?1 IS NULL OR s.source_name = ?1)
           AND (?2 IS NULL OR COALESCE(pi.canonical_project_id, s.project_id) = ?2)
           AND (?3 IS NULL OR (s.started_at IS NOT NULL AND s.started_at != '' AND substr(s.started_at,1,10) >= ?3))
           AND (?4 IS NULL OR (s.started_at IS NOT NULL AND s.started_at != '' AND substr(s.started_at,1,10) <= ?4))
           AND (?7 IS NULL OR instr(lower(COALESCE(s.title,'') || ' ' || COALESCE(p.name,'') || ' ' || COALESCE(s.primary_model,'')), ?7) > 0)
           AND (?8 IS NULL OR (s.parent_session_id = ?8 AND s.parent_kind IN ('subagent', 'thread')))
           {quality_clause}{nest_clause}
         ORDER BY {order} COALESCE(s.started_at, '') DESC, s.id ASC
         LIMIT ?5 OFFSET ?6"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt
        .query_map(
            params![
                scope.source,
                scope.project_id,
                from_day,
                to_day,
                fetch_limit,
                offset,
                text,
                scope.parent
            ],
            read_session,
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let has_more = rows.len() as i64 > limit;
    if has_more {
        rows.truncate(limit as usize);
    }
    Ok((rows, has_more))
}

#[allow(dead_code)]
pub fn list_sessions(
    conn: &Connection,
    source: Option<&str>,
    project_id: Option<i64>,
    limit: i64,
    offset: i64,
) -> Result<Vec<SessionListItem>> {
    Ok(list_sessions_page(conn, source, project_id, limit, offset)?.0)
}

#[allow(dead_code)]
pub fn get_session_detail(conn: &Connection, session_id: &str) -> Result<Option<SessionDetail>> {
    get_session_detail_paginated(conn, session_id, 500, 0)
}

/// Columns of an `EventItem`.
const EVENT_COLUMNS: &str = "id, seq, timestamp, role, event_type, model, content, tool_name, \
     is_error, input_tokens, output_tokens, \
     EXISTS (SELECT 1 FROM event_bodies b WHERE b.event_id = events.id), full_len, tool_call_id";

fn read_event(r: &rusqlite::Row<'_>) -> rusqlite::Result<EventItem> {
    Ok(EventItem {
        id: r.get(0)?,
        seq: r.get(1)?,
        timestamp: r.get(2)?,
        role: r.get(3)?,
        event_type: r.get(4)?,
        model: r.get(5)?,
        content: r.get(6)?,
        tool_name: r.get(7)?,
        is_error: r.get(8)?,
        input_tokens: r.get(9)?,
        output_tokens: r.get(10)?,
        is_cut: r.get(11)?,
        full_len: r.get(12)?,
        tool_call_id: r.get(13)?,
        target_path: None,
    })
}

/// The arguments that name the file of a call.
const FILE_KEYS: [&str; 10] = [
    "file_path",
    "filePath",
    "TargetFile",
    "targetFile",
    "target_file",
    "AbsolutePath",
    "relativeWorkspacePath",
    "path",
    "Path",
    "notebook_path",
];
/// Arguments longer than this are not read only for the name of the file.
const LONGEST_ARGUMENTS: i64 = 400_000;

/// The file that a call changes. Agents can write a long new text before the
/// name, and then the stored start of the arguments does not have it.
fn target_path(conn: &Connection, event: &EventItem) -> Result<Option<String>> {
    let tool = event.tool_name.as_deref().unwrap_or("").to_lowercase();
    let changes = ["edit", "replace", "write", "create_file"];
    let start = event.content.as_deref().unwrap_or("");
    if !event.is_cut
        || event.event_type != "tool_use"
        || event.full_len.unwrap_or(0) >= LONGEST_ARGUMENTS
        || !changes.iter().any(|word| tool.contains(word))
        || FILE_KEYS
            .iter()
            .any(|key| start.contains(&format!("\"{key}\"")))
    {
        return Ok(None);
    }
    let Some(text) = crate::adapters::store::full_text(conn, event.id)? else {
        return Ok(None);
    };
    let Ok(arguments) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Ok(None);
    };
    Ok(FILE_KEYS
        .iter()
        .filter_map(|key| arguments.get(key)?.as_str())
        .find(|path| !path.trim().is_empty())
        .map(String::from))
}

/// Results of the calls on a page that come after the page. Agents run calls
/// at the same time, so a page can end between a call and its result.
fn later_results(conn: &Connection, session: &str, page: &[EventItem]) -> Result<Vec<EventItem>> {
    let ids = |kind: &str| {
        page.iter()
            .filter(|e| e.event_type == kind)
            .filter_map(|e| e.tool_call_id.as_deref())
            .collect::<std::collections::HashSet<_>>()
    };
    let results = ids("tool_result");
    let mut open = ids("tool_use");
    open.retain(|id| !results.contains(id));
    let Some(last) = page.last().filter(|_| !open.is_empty()) else {
        return Ok(Vec::new());
    };
    let mut stmt = conn.prepare(&format!(
        "SELECT {EVENT_COLUMNS} FROM events
         WHERE session_id = ?1 AND seq > ?2 AND event_type = 'tool_result'
         ORDER BY seq LIMIT 200"
    ))?;
    let rows = stmt.query_map(params![session, last.seq], read_event)?;
    let mut found = Vec::new();
    for event in rows {
        let event = event?;
        if event
            .tool_call_id
            .as_deref()
            .is_some_and(|id| open.remove(id))
        {
            found.push(event);
        }
        if open.is_empty() {
            break;
        }
    }
    Ok(found)
}

pub fn get_session_detail_paginated(
    conn: &Connection,
    session_id: &str,
    limit: i64,
    offset: i64,
) -> Result<Option<SessionDetail>> {
    let limit = limit.max(1);
    let offset = offset.max(0);
    let found = conn
        .query_row(
            &format!(
                "SELECT {SESSION_COLUMNS}, s.cwd, s.cache_read_tokens, s.cache_write_tokens,
                        s.git_branch, s.git_commit, s.git_source, up.title, up.id, up.source_name
                 FROM sessions s
                 LEFT JOIN project_identity pi ON pi.project_id = s.project_id
                 LEFT JOIN projects p ON p.id = COALESCE(pi.canonical_project_id, s.project_id)
                 LEFT JOIN sessions up ON up.id = s.parent_session_id
                 WHERE s.id = ?1"
            ),
            params![session_id],
            |r| {
                let title = r.get(25)?;
                let parent: Option<String> = r.get(26)?;
                let parent = match parent {
                    Some(id) => Some(SessionRef {
                        id,
                        source_name: r.get(27)?,
                        title,
                    }),
                    None => None,
                };
                Ok(SessionDetail {
                    session: read_session(r)?,
                    cwd: r.get(19)?,
                    cache_read_tokens: r.get(20)?,
                    cache_write_tokens: r.get(21)?,
                    git_branch: r.get(22)?,
                    git_commit: r.get(23)?,
                    git_source: r.get(24)?,
                    parent,
                    children: Vec::new(),
                    events: Vec::new(),
                    later_results: Vec::new(),
                    event_total: 0,
                    event_offset: offset,
                    event_limit: limit,
                    has_more_events: false,
                })
            },
        )
        .optional()?;
    let Some(mut detail) = found else {
        return Ok(None);
    };
    if detail.session.child_count > 0 {
        let scope = SessionScope {
            parent: Some(session_id),
            ..Default::default()
        };
        detail.children = list_sessions_page_scoped(conn, &scope, 1_000, 0)?.0;
    }

    detail.event_total = conn.query_row(
        "SELECT COUNT(*) FROM events WHERE session_id = ?1 AND event_type != 'usage'",
        params![session_id],
        |r| r.get(0),
    )?;
    let mut stmt = conn.prepare(&format!(
        "SELECT {EVENT_COLUMNS} FROM events
         WHERE session_id = ?1 AND event_type != 'usage'
         ORDER BY seq ASC
         LIMIT ?2 OFFSET ?3"
    ))?;
    detail.events = stmt
        .query_map(params![session_id, limit, offset], read_event)?
        .collect::<Result<Vec<_>, _>>()?;
    for event in &mut detail.events {
        event.target_path = target_path(conn, event)?;
    }
    detail.has_more_events = offset.saturating_add(detail.events.len() as i64) < detail.event_total;
    if detail.has_more_events {
        detail.later_results = later_results(conn, session_id, &detail.events)?;
    }
    Ok(Some(detail))
}

pub fn search_events(conn: &Connection, query: &str, limit: i64) -> Result<Vec<SearchHit>> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    // Quote query for safe FTS5 phrase matching. A lone quote would otherwise
    // form an invalid FTS string; treat it as no results.
    if q.chars().all(|c| c == '"') {
        return Ok(Vec::new());
    }
    let escaped = format!("\"{}\"", q.replace('"', "\"\""));
    let mut stmt = conn.prepare(
        "SELECT
            e.session_id,
            s.title,
            s.source_name,
            e.seq,
            e.role,
            e.tool_name,
            snippet(events_fts, 0, '[', ']', '...', 24) AS snip
         FROM events_fts
         JOIN events e ON e.id = events_fts.rowid
         JOIN sessions s ON s.id = e.session_id
         WHERE events_fts MATCH ?1
         ORDER BY rank
         LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(params![escaped, limit], |r| {
            Ok(SearchHit {
                session_id: r.get(0)?,
                session_title: r.get(1)?,
                source_name: r.get(2)?,
                seq: r.get(3)?,
                role: r.get(4)?,
                tool_name: r.get(5)?,
                snippet: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[derive(Debug, Serialize)]
pub struct WorkFilterOption {
    pub name: String,
    pub sessions: i64,
}

#[derive(Debug, Serialize)]
pub struct WorkFilters {
    pub sources: Vec<WorkFilterOption>,
    pub models: Vec<WorkFilterOption>,
}

fn work_filter_options(
    conn: &Connection,
    column: &str,
    limit: i64,
) -> Result<Vec<WorkFilterOption>> {
    let sql = format!(
        "SELECT COALESCE(NULLIF({column}, ''), 'unknown') AS name, COUNT(*) AS sessions
         FROM sessions GROUP BY 1 ORDER BY sessions DESC, name ASC LIMIT ?1"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([limit], |r| {
        Ok(WorkFilterOption {
            name: r.get(0)?,
            sessions: r.get(1)?,
        })
    })?;
    Ok(rows.collect::<Result<Vec<_>, _>>()?)
}

/// Agents and models for the Work search filters.
pub fn work_filters(conn: &Connection) -> Result<WorkFilters> {
    Ok(WorkFilters {
        sources: work_filter_options(conn, "source_name", 50)?,
        models: work_filter_options(conn, "primary_model", 50)?,
    })
}

/// Projects whose name or folder contains every word of the query, in any order.
pub fn search_work_projects(conn: &Connection, query: &str) -> Result<Vec<ProjectBreakdown>> {
    let words: Vec<String> = query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|w| !w.is_empty())
        .collect();
    if words.is_empty() {
        return Ok(Vec::new());
    }
    let projects = list_projects(conn, 200)?;
    Ok(projects
        .into_iter()
        .filter(|p| {
            let haystack = format!("{} {}", p.name, p.root_path).to_lowercase();
            words.iter().all(|word| haystack.contains(word))
        })
        .take(6)
        .collect())
}

/// Unified Work search: one row per session, all words in any order, plus
/// title and project matches when no message has the words.
#[allow(clippy::too_many_arguments)]
pub fn search_work_sessions(
    conn: &Connection,
    query: &str,
    source: Option<&str>,
    model: Option<&str>,
    project_id: Option<i64>,
    from: Option<&str>,
    to: Option<&str>,
    limit: i64,
) -> Result<Vec<WorkSessionHit>> {
    let limit = limit.clamp(1, 200);
    let query = query.trim();
    let source = source
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let model = model
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let from_day = normalize_day(from);
    let to_day = normalize_day(to);
    let base = "(?1 IS NULL OR s.source_name = ?1)
        AND (?2 IS NULL OR lower(COALESCE(s.primary_model, '')) LIKE '%' || lower(?2) || '%')
        AND (?3 IS NULL OR COALESCE(pi.canonical_project_id, s.project_id) = ?3)
        AND (?4 IS NULL OR (s.started_at IS NOT NULL AND s.started_at != '' AND substr(s.started_at, 1, 10) >= ?4))
        AND (?5 IS NULL OR (s.started_at IS NOT NULL AND s.started_at != '' AND substr(s.started_at, 1, 10) <= ?5))";
    let joins = "LEFT JOIN project_identity pi ON pi.project_id = s.project_id
        LEFT JOIN projects p ON p.id = COALESCE(pi.canonical_project_id, s.project_id)";
    let mut out: Vec<WorkSessionHit> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();

    if query.is_empty() {
        if source.is_none()
            && model.is_none()
            && project_id.is_none()
            && from_day.is_none()
            && to_day.is_none()
        {
            return Ok(out);
        }
        let sql = format!(
            "SELECT s.id, s.title, s.source_name, COALESCE(pi.canonical_project_id, s.project_id),
                    p.name, s.primary_model, s.started_at
             FROM sessions s {joins}
             WHERE {base}
             ORDER BY COALESCE(s.started_at, '') DESC, s.id ASC LIMIT ?6"
        );
        let values: Vec<&dyn ToSql> =
            vec![&source, &model, &project_id, &from_day, &to_day, &limit];
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(&values[..])?;
        while let Some(r) = rows.next()? {
            out.push(WorkSessionHit {
                session_id: r.get(0)?,
                session_title: r.get(1)?,
                source_name: r.get(2)?,
                project_id: r.get(3)?,
                project_name: r.get(4)?,
                primary_model: r.get(5)?,
                started_at: r.get(6)?,
                seq: None,
                role: None,
                tool_name: None,
                snippet: String::new(),
                matches: 0,
            });
        }
        return Ok(out);
    }

    let tokens: Vec<String> = query
        .split_whitespace()
        .map(|t| t.replace('"', "\"\""))
        .filter(|t| t.chars().any(|c| c.is_alphanumeric() || c == '_'))
        .collect();
    if tokens.is_empty() {
        return Ok(out);
    }
    let fts = tokens
        .iter()
        .map(|t| format!("\"{t}\""))
        .collect::<Vec<_>>()
        .join(" ");
    let event_limit = (limit * 8).min(800);
    let sql = format!(
        "SELECT e.session_id, s.title, s.source_name, COALESCE(pi.canonical_project_id, s.project_id),
                p.name, s.primary_model, s.started_at, e.seq, e.role, e.tool_name,
                snippet(events_fts, 0, '[', ']', '...', 24)
         FROM events_fts
         JOIN events e ON e.id = events_fts.rowid
         JOIN sessions s ON s.id = e.session_id
         {joins}
         WHERE events_fts MATCH ?6 AND {base}
         ORDER BY rank
         LIMIT ?7"
    );
    let values: Vec<&dyn ToSql> = vec![
        &source,
        &model,
        &project_id,
        &from_day,
        &to_day,
        &fts,
        &event_limit,
    ];
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(&values[..])?;
    while let Some(r) = rows.next()? {
        let session_id: String = r.get(0)?;
        if let Some(&at) = index.get(&session_id) {
            out[at].matches += 1;
            continue;
        }
        if out.len() >= limit as usize {
            continue;
        }
        index.insert(session_id.clone(), out.len());
        out.push(WorkSessionHit {
            session_id,
            session_title: r.get(1)?,
            source_name: r.get(2)?,
            project_id: r.get(3)?,
            project_name: r.get(4)?,
            primary_model: r.get(5)?,
            started_at: r.get(6)?,
            seq: Some(r.get(7)?),
            role: Some(r.get(8)?),
            tool_name: r.get(9)?,
            snippet: r.get(10)?,
            matches: 1,
        });
    }

    // Sessions whose title or project has all the words, even if no message does.
    if out.len() < limit as usize {
        let mut conditions = vec![base.to_string()];
        for (i, _) in tokens.iter().enumerate() {
            conditions.push(format!(
                "instr(lower(COALESCE(s.title, '') || ' ' || COALESCE(p.name, '')), ?{}) > 0",
                i + 6
            ));
        }
        let sql = format!(
            "SELECT s.id, s.title, s.source_name, COALESCE(pi.canonical_project_id, s.project_id),
                    p.name, s.primary_model, s.started_at
             FROM sessions s {joins}
             WHERE {} ORDER BY COALESCE(s.started_at, '') DESC, s.id ASC LIMIT ?{}",
            conditions.join(" AND "),
            tokens.len() + 6
        );
        let mut values: Vec<&dyn ToSql> = vec![&source, &model, &project_id, &from_day, &to_day];
        for token in &tokens {
            values.push(token);
        }
        values.push(&limit);
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(&values[..])?;
        while let Some(r) = rows.next()? {
            if out.len() >= limit as usize {
                break;
            }
            let session_id: String = r.get(0)?;
            if index.contains_key(&session_id) {
                continue;
            }
            index.insert(session_id.clone(), out.len());
            out.push(WorkSessionHit {
                session_id,
                session_title: r.get(1)?,
                source_name: r.get(2)?,
                project_id: r.get(3)?,
                project_name: r.get(4)?,
                primary_model: r.get(5)?,
                started_at: r.get(6)?,
                seq: None,
                role: None,
                tool_name: None,
                snippet: String::new(),
                matches: 0,
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::memory_db;

    fn insert_session(conn: &Connection, id: &str, source: &str, started_at: &str) {
        conn.execute(
            "INSERT INTO sessions (
                id, source_name, title, primary_model, started_at, message_count,
                tool_call_count, input_tokens, output_tokens, estimated_cost_usd
             ) VALUES (?1, ?2, ?3, 'test-model', ?4, 1, 0, 0, 0, 0.0)",
            params![id, source, format!("Session {id}"), started_at],
        )
        .unwrap();
    }

    #[test]
    fn daily_usage_keeps_more_than_500_model_day_combinations() {
        let conn = memory_db();
        insert_session(&conn, "s1", "claude_code", "2026-01-11T00:00:00Z");
        let mut inserted = 0;
        for day_idx in 0..30 {
            let day = format!("2026-01-{:02}", day_idx + 1);
            for model_idx in 0..21 {
                conn.execute(
                    "INSERT INTO model_usage (session_id, model, day, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, turns, estimated_cost_usd)
                     VALUES ('s1', ?1, ?2, 100, 20, 0, 0, 1, 0.01)",
                    params![format!("model-{model_idx:02}"), day],
                )
                .unwrap();
                inserted += 1;
            }
        }
        assert_eq!(inserted, 630);

        let overview = get_overview(&conn).unwrap();
        assert_eq!(overview.daily_usage.len(), 630);
        assert!(overview
            .daily_usage
            .iter()
            .any(|p| p.day == "2026-01-30" && p.model == "model-20"));
        assert_eq!(overview.top_models.len(), 21);

        let ranged = get_overview_range(&conn, Some("2026-01-10"), Some("2026-01-12")).unwrap();
        assert_eq!(ranged.daily_usage.len(), 63);
        assert!(ranged
            .daily_usage
            .iter()
            .all(|p| p.day.as_str() >= "2026-01-10" && p.day.as_str() <= "2026-01-12"));
        assert_eq!(ranged.range_from.as_deref(), Some("2026-01-10"));
        assert_eq!(ranged.range_to.as_deref(), Some("2026-01-12"));
        assert_eq!(ranged.total_sessions, 1);
    }

    #[test]
    fn model_breakdown_aggregates_from_model_usage_with_distinct_sessions() {
        let conn = memory_db();
        insert_session(&conn, "s1", "claude_code", "2026-02-01T00:00:00Z");
        insert_session(&conn, "s2", "claude_code", "2026-02-01T00:01:00Z");
        let rows = [
            ("s1", "model-a", "2026-02-01", 1000, 200, 100, 0.10),
            ("s1", "model-a", "2026-02-02", 500, 100, 0, 0.05),
            ("s1", "model-b", "2026-02-01", 300, 50, 0, 0.03),
            ("s2", "model-a", "2026-02-01", 700, 70, 0, 0.07),
        ];
        for (sid, model, day, it, ot, cr, cost) in rows {
            conn.execute(
                "INSERT INTO model_usage (session_id, model, day, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, turns, estimated_cost_usd)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, 0, 1, ?7)",
                params![sid, model, day, it, ot, cr, cost],
            )
            .unwrap();
        }
        let overview = get_overview(&conn).unwrap();
        let model_a = overview
            .top_models
            .iter()
            .find(|m| m.model == "model-a")
            .unwrap();
        assert_eq!(model_a.sessions, 2);
        assert_eq!(model_a.input_tokens, 2200);
        assert_eq!(model_a.output_tokens, 370);
        assert_eq!(model_a.cache_read_tokens, 100);
        assert!((model_a.estimated_cost_usd - 0.22).abs() < 1e-9);
        let model_b = overview
            .top_models
            .iter()
            .find(|m| m.model == "model-b")
            .unwrap();
        assert_eq!(model_b.sessions, 1);
        assert_eq!(model_b.input_tokens, 300);
        assert!(
            (overview
                .top_models
                .iter()
                .map(|m| m.estimated_cost_usd)
                .sum::<f64>()
                - 0.25)
                .abs()
                < 1e-9
        );
    }

    #[test]
    fn session_detail_supports_pagination_beyond_500_events() {
        let conn = memory_db();
        insert_session(&conn, "long-session", "claude_code", "2026-03-01T00:00:00Z");
        for seq in 1..=620 {
            conn.execute(
                "INSERT INTO events (session_id, seq, timestamp, role, event_type, content)
                 VALUES ('long-session', ?1, '2026-03-01T00:00:00Z', 'assistant', 'message', ?2)",
                params![seq, format!("event-{seq}")],
            )
            .unwrap();
        }
        let first = get_session_detail(&conn, "long-session").unwrap().unwrap();
        assert_eq!(first.events.len(), 500);
        assert_eq!(first.event_total, 620);
        assert_eq!(first.event_offset, 0);
        assert_eq!(first.event_limit, 500);
        assert!(first.has_more_events);
        assert_eq!(first.events.last().unwrap().seq, 500);

        let middle = get_session_detail_paginated(&conn, "long-session", 200, 500)
            .unwrap()
            .unwrap();
        assert_eq!(middle.events.len(), 120);
        assert_eq!(middle.event_offset, 500);
        assert!(!middle.has_more_events);
        assert_eq!(middle.events.first().unwrap().seq, 501);
        assert_eq!(middle.events.last().unwrap().seq, 620);
        assert_eq!(
            middle.events.last().unwrap().content.as_deref(),
            Some("event-620")
        );

        let tail = get_session_detail_paginated(&conn, "long-session", 100, 510)
            .unwrap()
            .unwrap();
        assert_eq!(tail.events.len(), 100);
        assert!(tail.has_more_events);
        assert_eq!(tail.events.first().unwrap().seq, 511);
        assert_eq!(tail.events.last().unwrap().seq, 610);
    }

    fn pagination_case(total: usize) -> Vec<(usize, bool)> {
        let conn = memory_db();
        for i in 0..total {
            insert_session(
                &conn,
                &format!("s-{i:03}"),
                "claude_code",
                &format!("2026-04-01T00:{:02}:00Z", i % 60),
            );
        }
        let mut out = Vec::new();
        let mut offset = 0;
        loop {
            let (rows, has_more) = list_sessions_page(&conn, None, None, 50, offset).unwrap();
            out.push((rows.len(), has_more));
            if !has_more {
                break;
            }
            offset += rows.len() as i64;
        }
        out
    }

    #[test]
    fn session_pagination_exact_multiples() {
        assert_eq!(pagination_case(49), vec![(49, false)]);
        assert_eq!(pagination_case(50), vec![(50, false)]);
        assert_eq!(pagination_case(51), vec![(50, true), (1, false)]);
        assert_eq!(pagination_case(100), vec![(50, true), (50, false)]);
        assert_eq!(
            pagination_case(101),
            vec![(50, true), (50, true), (1, false)]
        );
    }

    #[test]
    fn overview_returns_all_models_with_family_and_excludes_synthetic() {
        let conn = memory_db();
        insert_session(&conn, "s1", "claude_code", "2026-02-01T00:00:00Z");
        for idx in 0..25 {
            conn.execute(
                "INSERT INTO model_usage (session_id, model, day, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, turns, estimated_cost_usd)
                 VALUES ('s1', ?1, '2026-02-01', 100, 20, 10, 0, 2, 0.01)",
                params![format!("claude-model-{idx:02}")],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO model_usage (session_id, model, day, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, turns, estimated_cost_usd)
             VALUES ('s1', '<synthetic>', '2026-02-01', 100, 20, 0, 0, 1, 0.01)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO model_usage (session_id, model, day, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, turns, estimated_cost_usd)
             VALUES ('s1', 'unknown', '2026-02-01', 100, 20, 0, 0, 1, 0.01)",
            [],
        )
        .unwrap();
        let overview = get_overview(&conn).unwrap();
        assert_eq!(overview.total_models, 25);
        assert_eq!(overview.top_models.len(), 26);
        assert!(!overview.top_models.iter().any(|m| m.model == "<synthetic>"));
        let first = overview.top_models.first().unwrap();
        assert_eq!(first.model_family, "claude");
        assert_eq!(first.turns, 2);
        assert!(!overview
            .daily_usage
            .iter()
            .any(|d| d.model == "<synthetic>"));
        assert_eq!(model_family("gemini-4-neon-medium"), "gemini");
        assert_eq!(model_family("gpt-6.3-astra"), "openai");
        assert_eq!(model_family("deepseek-v4-pro"), "deepseek");
        assert_eq!(model_family("minimax-m2"), "open");
        assert_eq!(model_family("claude-opus-5-5"), "claude");
        assert_eq!(model_family("mystery-model"), "other");
    }

    #[test]
    fn empty_historical_range_and_zero_denominator_comparison() {
        let conn = memory_db();
        insert_session(&conn, "s1", "claude_code", "2026-07-10T10:00:00Z");
        conn.execute(
            "INSERT INTO model_usage (session_id, model, day, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, turns, estimated_cost_usd)
             VALUES ('s1', 'gemini-2.5-pro', '2026-07-10', 100, 20, 0, 0, 1, 0.01)",
            [],
        )
        .unwrap();
        let empty = get_overview_range(&conn, Some("2025-01-01"), Some("2025-01-31")).unwrap();
        assert_eq!(empty.total_sessions, 0);
        assert_eq!(empty.total_input_tokens, 0);
        assert!(empty.daily_usage.is_empty());
        assert!(empty.top_models.is_empty());

        let range = DateRange::resolve_at(
            Some("custom"),
            Some("2026-07-01"),
            Some("2026-07-15"),
            chrono::NaiveDate::from_ymd_opt(2026, 7, 15).unwrap(),
        );
        let overview = get_overview_with_options(&conn, &range, "previous").unwrap();
        let comparison = overview.comparison.expect("comparison present");
        assert_eq!(comparison.previous.sessions, 0.0);
        let sessions_change = comparison
            .changes
            .iter()
            .find(|c| c.key == "sessions")
            .unwrap();
        assert!(!sessions_change.baseline_available);
        assert!(sessions_change.relative_change_percent.is_none());
    }

    #[test]
    fn session_quality_filters_select_affected_rows() {
        let conn = memory_db();
        insert_session(&conn, "assoc", "claude_code", "2026-07-10T10:00:00Z");
        conn.execute("INSERT INTO projects (id,name,root_path,created_at,updated_at) VALUES (1,'p','/tmp/synthetic/p','2026-01-01','2026-01-01')", []).unwrap();
        conn.execute("UPDATE sessions SET project_id = 1, project_provenance='explicit_cwd', project_confidence=1.0 WHERE id='assoc'", []).unwrap();
        conn.execute(
            "INSERT INTO sessions (id, source_name, title, primary_model, started_at) VALUES ('missing','claude_code','Missing','<synthetic>',NULL)",
            [],
        )
        .unwrap();
        let (rows, _) =
            list_sessions_page_filtered(&conn, None, None, Some("unassociated"), 50, 0).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "missing");
        let (rows, _) =
            list_sessions_page_filtered(&conn, None, None, Some("missing_timestamps"), 50, 0)
                .unwrap();
        assert_eq!(rows.len(), 1);
        let (rows, _) =
            list_sessions_page_filtered(&conn, None, None, Some("unknown_model"), 50, 0).unwrap();
        assert_eq!(rows.len(), 1);
        let (rows, _) =
            list_sessions_page_filtered(&conn, None, None, Some("zero_tokens"), 50, 0).unwrap();
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn overview_distinguishes_token_types_cost_and_missing_instrumentation() {
        let conn = memory_db();
        insert_session(&conn, "s1", "claude_code", "2026-08-01T10:00:00Z");
        conn.execute(
            "UPDATE sessions SET input_tokens = 1000, output_tokens = 200, cache_read_tokens = 50, cache_write_tokens = 25, estimated_cost_usd = 0.5 WHERE id = 's1'",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO model_usage (session_id, model, day, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, turns, estimated_cost_usd, pricing_status, pricing_coverage)
             VALUES ('s1','claude-sonnet-5-5','2026-08-01',1000,200,50,25,1,0.5,'estimated',1.0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO model_usage (session_id, model, day, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, turns, estimated_cost_usd, pricing_status, pricing_coverage)
             VALUES ('s1','mystery-model','2026-08-01',300,0,0,0,1,0.0,'unknown_model',0.0)",
            [],
        )
        .unwrap();
        // Second session has no recorded tokens / model usage rows.
        conn.execute(
            "INSERT INTO sessions (id, source_name, title, primary_model, started_at) VALUES ('s2','claude_code','No usage','unknown','2026-08-02T10:00:00Z')",
            [],
        )
        .unwrap();
        let overview = get_overview_for_test(&conn);
        assert_eq!(overview.total_input_tokens, 1300);
        assert_eq!(overview.total_output_tokens, 200);
        assert_eq!(overview.total_cache_read_tokens, 50);
        assert_eq!(overview.total_cache_write_tokens, 25);
        assert_eq!(overview.sessions_zero_token, 1);
        assert_eq!(overview.sessions_without_model_usage, 1);
        assert_eq!(overview.unknown_model_tokens, 300);
        assert!(overview.token_pricing_coverage < 1.0);
        assert_eq!(overview.pricing_source, crate::pricing::PRICING_SOURCE);
        let model = overview
            .top_models
            .iter()
            .find(|m| m.model == "claude-sonnet-5-5")
            .unwrap();
        assert_eq!(model.cache_write_tokens, 25);
        assert_eq!(model.pricing_status, "estimated");
        let unknown = overview
            .top_models
            .iter()
            .find(|m| m.model == "mystery-model")
            .unwrap();
        assert_eq!(unknown.pricing_status, "includes_unknown_model");
    }

    fn get_overview_for_test(conn: &Connection) -> OverviewResponse {
        get_overview(conn).unwrap()
    }

    #[test]
    fn empty_database_overview_and_queries() {
        let conn = memory_db();
        let overview = get_overview(&conn).unwrap();
        assert_eq!(overview.total_sessions, 0);
        assert_eq!(overview.total_projects, 0);
        assert_eq!(overview.total_models, 0);
        assert_eq!(overview.total_input_tokens, 0);
        assert_eq!(overview.estimated_cost_usd, 0.0);
        assert!(overview.daily_usage.is_empty());
        assert!(overview.top_models.is_empty());
        assert!(overview.top_projects.is_empty());
        assert!(overview.top_tools.is_empty());

        let ranged = get_overview_range(&conn, Some("2026-01-01"), Some("2026-01-31")).unwrap();
        assert_eq!(ranged.total_sessions, 0);
        assert!(ranged.daily_usage.is_empty());
        assert!(list_projects(&conn, 100).unwrap().is_empty());
        let (rows, has_more) = list_sessions_page(&conn, None, None, 50, 0).unwrap();
        assert!(rows.is_empty());
        assert!(!has_more);
        assert!(get_session_detail(&conn, "missing").unwrap().is_none());
        assert!(search_events(&conn, "anything", 40).unwrap().is_empty());
        assert!(search_events(&conn, "\"", 40).unwrap().is_empty());
    }

    #[test]
    fn work_search_matches_all_words_in_any_order_and_one_row_per_session() {
        let conn = memory_db();
        conn.execute(
            "INSERT INTO projects (id, name, root_path, created_at, updated_at)
             VALUES (1, 'parser', '/work/parser', '', '')",
            [],
        )
        .unwrap();
        insert_session(&conn, "s1", "claude_code", "2026-12-01T10:00:00Z");
        insert_session(&conn, "s2", "opencode", "2026-12-02T10:00:00Z");
        insert_session(&conn, "s3", "claude_code", "2026-12-03T10:00:00Z");
        conn.execute_batch(
            "UPDATE sessions SET project_id = 1, primary_model = 'claude-opus-5-5' WHERE id = 's1';
             UPDATE sessions SET primary_model = 'gemini-4-neon' WHERE id = 's2';
             UPDATE sessions SET title = 'Benchmark harness notes' WHERE id = 's3';
             INSERT INTO events (session_id, seq, timestamp, role, event_type, content) VALUES
               ('s1', 1, '2026-12-01T10:00:00Z', 'user', 'message', 'Run the benchmark harness now'),
               ('s1', 2, '2026-12-01T10:01:00Z', 'assistant', 'message', 'The harness ran the benchmark twice'),
               ('s2', 1, '2026-12-02T10:00:00Z', 'user', 'message', 'Benchmark results for another harness');",
        )
        .unwrap();

        // Words match in any order, and a session appears once.
        let hits =
            search_work_sessions(&conn, "harness benchmark", None, None, None, None, None, 20)
                .unwrap();
        assert_eq!(hits.len(), 3);
        let first = hits.iter().find(|h| h.session_id == "s1").unwrap();
        assert_eq!(first.matches, 2);
        assert_eq!(first.project_name.as_deref(), Some("parser"));
        assert!(first.snippet.to_lowercase().contains("benchmark"));
        assert_eq!(
            hits.iter().find(|h| h.session_id == "s2").unwrap().matches,
            1
        );
        assert_eq!(
            hits.iter().find(|h| h.session_id == "s3").unwrap().matches,
            0
        );

        // Title matches appear when no message has both words.
        let title =
            search_work_sessions(&conn, "benchmark notes", None, None, None, None, None, 20)
                .unwrap();
        assert_eq!(title.len(), 1);
        assert_eq!(title[0].session_id, "s3");
        assert_eq!(title[0].matches, 0);

        // Filters: agent, model, project, dates.
        assert_eq!(
            search_work_sessions(
                &conn,
                "benchmark harness",
                Some("opencode"),
                None,
                None,
                None,
                None,
                20
            )
            .unwrap()
            .len(),
            1
        );
        assert_eq!(
            search_work_sessions(
                &conn,
                "benchmark harness",
                None,
                Some("gemini-4"),
                None,
                None,
                None,
                20
            )
            .unwrap()
            .len(),
            1
        );
        assert_eq!(
            search_work_sessions(
                &conn,
                "benchmark harness",
                None,
                None,
                Some(1),
                None,
                None,
                20
            )
            .unwrap()
            .len(),
            1
        );
        assert_eq!(
            search_work_sessions(
                &conn,
                "benchmark harness",
                None,
                None,
                None,
                Some("2026-12-02"),
                None,
                20
            )
            .unwrap()
            .len(),
            2
        );
        assert_eq!(
            search_work_sessions(
                &conn,
                "benchmark harness",
                None,
                None,
                None,
                None,
                Some("2026-12-01"),
                20
            )
            .unwrap()
            .len(),
            1
        );
        // An empty query with a filter lists sessions.
        assert_eq!(
            search_work_sessions(&conn, "", Some("claude_code"), None, None, None, None, 20)
                .unwrap()
                .len(),
            2
        );
        // Punctuation-only queries return nothing instead of failing.
        assert!(
            search_work_sessions(&conn, "\"", None, None, None, None, None, 20)
                .unwrap()
                .is_empty()
        );

        let projects = search_work_projects(&conn, "pars").unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0].name, "parser");
        let filters = work_filters(&conn).unwrap();
        assert!(filters
            .sources
            .iter()
            .any(|s| s.name == "claude_code" && s.sessions == 2));
        assert!(filters.models.iter().any(|m| m.name == "claude-opus-5-5"));
    }
}
