use anyhow::Result;
use rusqlite::{params, Connection};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct SourceStatus {
    pub name: String,
    pub display_name: String,
    pub root_path: String,
    pub detected: bool,
    pub last_scanned_at: Option<String>,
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
    pub total_tool_calls: i64,
    pub total_corrections: i64,
    pub total_errors: i64,
    pub estimated_cost_usd: f64,
    pub daily_usage: Vec<DailyUsagePoint>,
    pub top_models: Vec<ModelBreakdown>,
    pub top_projects: Vec<ProjectBreakdown>,
    pub top_tools: Vec<ToolBreakdown>,
    pub range_from: Option<String>,
    pub range_to: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct DailyUsagePoint {
    pub day: String,
    pub model: String,
    pub tokens: i64,
    pub cost_usd: f64,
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
    pub estimated_cost_usd: f64,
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
    pub message_count: i64,
    pub tool_call_count: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub estimated_cost_usd: f64,
    pub correction_signals: i64,
    pub error_signals: i64,
}

#[derive(Debug, Serialize)]
pub struct EventItem {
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
}

#[derive(Debug, Serialize)]
pub struct SessionDetail {
    pub session: SessionListItem,
    pub cwd: Option<String>,
    pub events: Vec<EventItem>,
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

pub fn get_status(
    conn: &Connection,
    db_path: &str,
    fireworks_configured: bool,
) -> Result<AppStatus> {
    let mut stmt = conn
        .prepare("SELECT name, root_path, detected, last_scanned_at FROM sources ORDER BY name")?;
    let sources = stmt
        .query_map([], |row| {
            let name: String = row.get(0)?;
            Ok(SourceStatus {
                display_name: crate::discovery::display_name_for(&name),
                name,
                root_path: row.get(1)?,
                detected: row.get::<_, i64>(2)? != 0,
                last_scanned_at: row.get(3)?,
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

/// Overview analytics with optional inclusive YYYY-MM-DD date bounds.
///
/// When a range is supplied, every metric in the response (summary totals,
/// daily usage, models, projects and tools) is scoped to that period.
/// Model breakdowns are aggregated from `model_usage`, where each row is keyed
/// by (session_id, model, day). Session counts per model are distinct, so a
/// session that switches models is counted once for each model it used without
/// double-counting days within the same model. Usage with missing model data is
/// stored under `unknown` (or an adapter-specific placeholder such as
/// `codex-unknown`) and remains visible in the model breakdown so no tokens or
/// estimated cost are silently dropped; `total_models` excludes `unknown`.
pub fn get_overview_range(
    conn: &Connection,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<OverviewResponse> {
    let from = normalize_day(from);
    let to = normalize_day(to);
    let range_active = from.is_some() || to.is_some();

    let (
        total_sessions,
        total_input_tokens,
        total_output_tokens,
        total_cache_read_tokens,
        total_tool_calls,
        total_corrections,
        total_errors,
        estimated_cost_usd,
    ) = conn.query_row(
        "SELECT
            COUNT(*),
            COALESCE(SUM(s.input_tokens), 0),
            COALESCE(SUM(s.output_tokens), 0),
            COALESCE(SUM(s.cache_read_tokens), 0),
            COALESCE(SUM(s.tool_call_count), 0),
            COALESCE(SUM(s.correction_signals), 0),
            COALESCE(SUM(s.error_signals), 0),
            COALESCE(SUM(s.estimated_cost_usd), 0.0)
         FROM sessions s
         WHERE (?1 IS NULL OR substr(s.started_at, 1, 10) >= ?1)
           AND (?2 IS NULL OR substr(s.started_at, 1, 10) <= ?2)",
        params![from, to],
        |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        },
    )?;

    let total_projects: i64 = if range_active {
        conn.query_row(
            "SELECT COUNT(DISTINCT s.project_id)
             FROM sessions s
             WHERE s.project_id IS NOT NULL
               AND (?1 IS NULL OR substr(s.started_at, 1, 10) >= ?1)
               AND (?2 IS NULL OR substr(s.started_at, 1, 10) <= ?2)",
            params![from, to],
            |r| r.get(0),
        )?
    } else {
        conn.query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))?
    };

    let total_models: i64 = conn.query_row(
        "SELECT COUNT(DISTINCT mu.model)
         FROM model_usage mu
         WHERE mu.model IS NOT NULL
           AND mu.model != ''
           AND mu.model != 'unknown'
           AND mu.model != '<synthetic>'
           AND (?1 IS NULL OR mu.day >= ?1)
           AND (?2 IS NULL OR mu.day <= ?2)",
        params![from, to],
        |r| r.get(0),
    )?;

    // Complete daily coverage for the requested period; no arbitrary row cap.
    // `tokens` is input_tokens + output_tokens, matching the summary token cards.
    // Cache-read tokens are reported separately in model breakdowns.
    let mut daily_stmt = conn.prepare(
        "SELECT day, model, SUM(input_tokens + output_tokens) AS toks, SUM(estimated_cost_usd) AS cost
         FROM model_usage
         WHERE day != '1970-01-01'
           AND model != '<synthetic>'
           AND (?1 IS NULL OR day >= ?1)
           AND (?2 IS NULL OR day <= ?2)
         GROUP BY day, model
         ORDER BY day ASC, model ASC",
    )?;
    let daily_usage = daily_stmt
        .query_map(params![from, to], |r| {
            Ok(DailyUsagePoint {
                day: r.get(0)?,
                model: r.get(1)?,
                tokens: r.get(2)?,
                cost_usd: r.get(3)?,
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
            COALESCE(SUM(mu.estimated_cost_usd), 0.0)
         FROM model_usage mu
         WHERE mu.model != '<synthetic>'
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
                estimated_cost_usd: r.get(6)?,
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
         ORDER BY calls DESC, tc.tool_name ASC
         LIMIT 15",
    )?;
    let top_tools = tool_stmt
        .query_map(params![from, to], |r| {
            Ok(ToolBreakdown {
                tool_name: r.get(0)?,
                calls: r.get(1)?,
                errors: r.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(OverviewResponse {
        total_sessions,
        total_projects,
        total_models,
        total_input_tokens,
        total_output_tokens,
        total_cache_read_tokens,
        total_tool_calls,
        total_corrections,
        total_errors,
        estimated_cost_usd,
        daily_usage,
        top_models,
        top_projects,
        top_tools,
        range_from: from,
        range_to: to,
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
            p.id, p.name, p.root_path, p.primary_language, p.has_agents_md, p.has_claude_md,
            COUNT(s.id) AS sessions,
            COALESCE(SUM(s.input_tokens + s.output_tokens), 0) AS toks,
            COALESCE(SUM(s.estimated_cost_usd), 0.0) AS cost,
            COALESCE(SUM(s.correction_signals), 0) AS corr,
            COALESCE(SUM(s.error_signals), 0) AS errs
         FROM projects p
         LEFT JOIN sessions s ON s.project_id = p.id
           AND (?1 IS NULL OR substr(s.started_at, 1, 10) >= ?1)
           AND (?2 IS NULL OR substr(s.started_at, 1, 10) <= ?2)
         GROUP BY p.id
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
    let limit = limit.max(1);
    let offset = offset.max(0);
    let fetch_limit = limit.saturating_add(1);
    let mut stmt = conn.prepare(
        "SELECT
            s.id, s.source_name, p.name, s.title, s.primary_model, s.started_at,
            s.message_count, s.tool_call_count, s.input_tokens, s.output_tokens,
            s.estimated_cost_usd, s.correction_signals, s.error_signals
         FROM sessions s
         LEFT JOIN projects p ON p.id = s.project_id
         WHERE (?1 IS NULL OR s.source_name = ?1)
           AND (?2 IS NULL OR s.project_id = ?2)
         ORDER BY COALESCE(s.started_at, '') DESC, s.id ASC
         LIMIT ?3 OFFSET ?4",
    )?;
    let mut rows = stmt
        .query_map(params![source, project_id, fetch_limit, offset], |r| {
            Ok(SessionListItem {
                id: r.get(0)?,
                source_name: r.get(1)?,
                project_name: r.get(2)?,
                title: r.get(3)?,
                primary_model: r.get(4)?,
                started_at: r.get(5)?,
                message_count: r.get(6)?,
                tool_call_count: r.get(7)?,
                input_tokens: r.get(8)?,
                output_tokens: r.get(9)?,
                estimated_cost_usd: r.get(10)?,
                correction_signals: r.get(11)?,
                error_signals: r.get(12)?,
            })
        })?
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

pub fn get_session_detail_paginated(
    conn: &Connection,
    session_id: &str,
    limit: i64,
    offset: i64,
) -> Result<Option<SessionDetail>> {
    let limit = limit.max(1);
    let offset = offset.max(0);
    let session_row = conn.query_row(
        "SELECT
            s.id, s.source_name, p.name, s.title, s.primary_model, s.started_at,
            s.message_count, s.tool_call_count, s.input_tokens, s.output_tokens,
            s.estimated_cost_usd, s.correction_signals, s.error_signals, s.cwd
         FROM sessions s
         LEFT JOIN projects p ON p.id = s.project_id
         WHERE s.id = ?1",
        params![session_id],
        |r| {
            Ok((
                SessionListItem {
                    id: r.get(0)?,
                    source_name: r.get(1)?,
                    project_name: r.get(2)?,
                    title: r.get(3)?,
                    primary_model: r.get(4)?,
                    started_at: r.get(5)?,
                    message_count: r.get(6)?,
                    tool_call_count: r.get(7)?,
                    input_tokens: r.get(8)?,
                    output_tokens: r.get(9)?,
                    estimated_cost_usd: r.get(10)?,
                    correction_signals: r.get(11)?,
                    error_signals: r.get(12)?,
                },
                r.get::<_, Option<String>>(13)?,
            ))
        },
    );

    let (session, cwd) = match session_row {
        Ok(v) => v,
        Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
        Err(e) => return Err(e.into()),
    };

    let event_total: i64 = conn.query_row(
        "SELECT COUNT(*) FROM events WHERE session_id = ?1",
        params![session_id],
        |r| r.get(0),
    )?;

    let mut ev_stmt = conn.prepare(
        "SELECT seq, timestamp, role, event_type, model, content, tool_name, is_error, input_tokens, output_tokens
         FROM events
         WHERE session_id = ?1
         ORDER BY seq ASC
         LIMIT ?2 OFFSET ?3",
    )?;
    let events = ev_stmt
        .query_map(params![session_id, limit, offset], |r| {
            Ok(EventItem {
                seq: r.get(0)?,
                timestamp: r.get(1)?,
                role: r.get(2)?,
                event_type: r.get(3)?,
                model: r.get(4)?,
                content: r.get(5)?,
                tool_name: r.get(6)?,
                is_error: r.get::<_, i64>(7)? != 0,
                input_tokens: r.get(8)?,
                output_tokens: r.get(9)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more_events = offset.saturating_add(events.len() as i64) < event_total;

    Ok(Some(SessionDetail {
        session,
        cwd,
        events,
        event_total,
        event_offset: offset,
        event_limit: limit,
        has_more_events,
    }))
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
}
