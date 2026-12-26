//! Deterministic Harness x Model x Task-Archetype attribution with telemetry
//! coverage and comparability guardrails. Zero LLM calls.

use anyhow::Result;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};

use super::schema::now_rfc3339;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessAttributionCell {
    pub harness: String,
    pub model: String,
    pub archetype: String,
    pub sessions: i64,
    pub tool_calls: i64,
    pub error_events: i64,
    pub errors_per_100_tool_calls: f64,
    pub repeat_edit_or_retry_sessions: i64,
    pub estimated_cost_usd: f64,
    pub median_tokens_per_session: f64,
    pub telemetry_coverage: f64,
    pub tool_result_coverage: f64,
    pub token_coverage: f64,
    pub comparable: bool,
    pub caveat: Option<String>,
    pub linked_environment_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HarnessAttributionResponse {
    pub generated_at: String,
    pub from: Option<String>,
    pub to: Option<String>,
    pub project_id: Option<i64>,
    pub min_sessions: i64,
    pub cells: Vec<HarnessAttributionCell>,
    pub notes: Vec<String>,
}

pub fn normalize_model(raw: Option<&str>) -> String {
    let mut value = raw
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
        .replace(' ', "-");
    if value.is_empty() || value == "unknown" || value == "<synthetic>" {
        return "unknown".to_string();
    }
    if let Some(rest) = value.rsplit('/').next() {
        value = rest.to_string();
    }
    value
}

fn archetype_from_category(category: &str) -> Option<&'static str> {
    let c = category.to_ascii_lowercase();
    if c.contains("test") || c.contains("debug") || c.contains("bug") {
        Some("testing_debug")
    } else if c.contains("data") || c.contains("ml") || c.contains("experiment") {
        Some("data_ml")
    } else if c.contains("research")
        || c.contains("explor")
        || c.contains("understand")
        || c.contains("documentation")
        || c.contains("planning")
    {
        Some("exploration")
    } else if c.contains("feature")
        || c.contains("implement")
        || c.contains("refactor")
        || c.contains("migration")
        || c.contains("deploy")
        || c.contains("review")
    {
        Some("implementation")
    } else {
        None
    }
}

struct ModelUsageRow {
    model: String,
    day: String,
    tokens: i64,
    cost: f64,
}

#[derive(Default)]
struct SessionInfo {
    harness: String,
    primary_model: String,
    started_at: Option<String>,
    tokens: i64,
    tool_calls: i64,
    session_error_signals: i64,
    tool_call_errors: Option<i64>,
    event_errors: Option<i64>,
    error_events: i64,
    cost: f64,
    usage: Vec<ModelUsageRow>,
    tool_uses: i64,
    tool_results: i64,
    retries_or_corrections: i64,
    archetype: String,
}

fn day_prefix(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let prefix = trimmed.get(..10)?;
    let bytes = prefix.as_bytes();
    if bytes[4] == b'-'
        && bytes[7] == b'-'
        && prefix.chars().filter(|c| c.is_ascii_digit()).count() == 8
    {
        Some(prefix)
    } else {
        None
    }
}

fn day_in_range(day: &str, from: Option<&str>, to: Option<&str>) -> bool {
    let Some(prefix) = day_prefix(day) else {
        return false;
    };
    if let Some(start) = from {
        if prefix < start {
            return false;
        }
    }
    if let Some(end) = to {
        if prefix > end {
            return false;
        }
    }
    true
}

fn median_f64(values: &[f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = sorted.len() / 2;
    if sorted.len().is_multiple_of(2) {
        (sorted[mid - 1] + sorted[mid]) / 2.0
    } else {
        sorted[mid]
    }
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1",
        params![name],
        |_| Ok(()),
    )
    .is_ok()
}

pub fn get_harness_attribution(
    conn: &Connection,
    from: Option<&str>,
    to: Option<&str>,
    project_id: Option<i64>,
    min_sessions: i64,
) -> Result<HarnessAttributionResponse> {
    let min_sessions = min_sessions.clamp(1, 1000);
    let has_identity = table_exists(conn, "project_identity");
    let has_metrics = table_exists(conn, "session_intervention_metrics");
    let project_clause = if has_identity {
        "(?1 IS NULL OR s.project_id = ?1 OR s.project_id IN (SELECT project_id FROM project_identity WHERE canonical_project_id = ?1))"
    } else {
        "(?1 IS NULL OR s.project_id = ?1)"
    };
    let sql = format!(
        "SELECT s.id, s.source_name, s.primary_model, s.started_at,
                COALESCE(s.input_tokens,0) + COALESCE(s.output_tokens,0) + COALESCE(s.cache_read_tokens,0) + COALESCE(s.cache_write_tokens,0),
                COALESCE(s.tool_call_count,0), COALESCE(s.error_signals,0), COALESCE(s.estimated_cost_usd,0.0)
         FROM sessions s
         WHERE {project_clause}
         ORDER BY s.id ASC"
    );
    let mut sessions: BTreeMap<String, SessionInfo> = BTreeMap::new();
    {
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(params![project_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, i64>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, f64>(7)?,
            ))
        })?;
        for row in rows {
            let (id, harness, model, started_at, tokens, tool_calls, error_signals, cost) = row?;
            sessions.insert(
                id.clone(),
                SessionInfo {
                    harness,
                    primary_model: normalize_model(model.as_deref()),
                    started_at,
                    tokens,
                    tool_calls,
                    session_error_signals: error_signals,
                    cost,
                    ..Default::default()
                },
            );
        }
    }

    // Per-model usage rows for multi-model sessions.
    if table_exists(conn, "model_usage") {
        let mut stmt = conn.prepare(
            "SELECT session_id, model, day,
                    COALESCE(input_tokens,0) + COALESCE(output_tokens,0) + COALESCE(cache_read_tokens,0) + COALESCE(cache_write_tokens,0),
                    COALESCE(estimated_cost_usd,0.0)
             FROM model_usage
             ORDER BY session_id ASC, day ASC, model ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, f64>(4)?,
            ))
        })?;
        for row in rows {
            let (sid, model, day, tokens, cost) = row?;
            if let Some(info) = sessions.get_mut(&sid) {
                info.usage.push(ModelUsageRow {
                    model: normalize_model(Some(&model)),
                    day,
                    tokens,
                    cost,
                });
            }
        }
    }

    // Tool call aggregates. Tool call errors are kept as a single preferred source.
    {
        let mut stmt = conn.prepare(
            "SELECT session_id, COUNT(*),
                    COALESCE(SUM(CASE WHEN is_error != 0 THEN 1 ELSE 0 END), 0)
             FROM tool_calls GROUP BY session_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (sid, tc, tc_err) = row?;
            if let Some(info) = sessions.get_mut(&sid) {
                if info.tool_calls == 0 {
                    info.tool_calls = tc;
                }
                info.tool_call_errors = Some(tc_err);
            }
        }
    }
    // Event aggregates. Event error counts are kept as a fallback source.
    {
        let mut stmt = conn.prepare(
            "SELECT session_id,
                    COALESCE(SUM(CASE WHEN event_type = 'tool_use' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN event_type = 'tool_result' THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN is_error != 0 THEN 1 ELSE 0 END), 0)
             FROM events GROUP BY session_id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        for row in rows {
            let (sid, uses, results, errs) = row?;
            if let Some(info) = sessions.get_mut(&sid) {
                info.tool_uses = uses;
                info.tool_results = results;
                info.event_errors = Some(errs);
            }
        }
    }
    // Intervention metrics for retries/corrections. Repeated content is not a retry.
    if has_metrics {
        let mut stmt = conn.prepare(
            "SELECT session_id, COALESCE(candidate_retries,0), COALESCE(candidate_corrections,0)
             FROM session_intervention_metrics",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?;
        for row in rows {
            let (sid, retries, corrections) = row?;
            if let Some(info) = sessions.get_mut(&sid) {
                info.retries_or_corrections = retries + corrections;
            }
        }
    }
    // Task category per session (first category observed).
    let mut category_map: HashMap<String, String> = HashMap::new();
    if table_exists(conn, "tasks") {
        let columns = crate::adapters::table_columns(conn, "tasks")?;
        if columns.iter().any(|c| c == "session_id") {
            let mut stmt = conn.prepare(
                "SELECT session_id, category FROM tasks
                 WHERE session_id IS NOT NULL AND category IS NOT NULL AND trim(category) != ''
                 ORDER BY id ASC",
            )?;
            let rows =
                stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (sid, category) = row?;
                category_map.entry(sid).or_insert(category);
            }
        }
    }
    for (sid, info) in sessions.iter_mut() {
        // Single consistent error source: tool_calls when present, else events, else session signals.
        info.error_events = if let Some(errs) = info.tool_call_errors {
            errs
        } else if let Some(errs) = info.event_errors {
            errs
        } else {
            info.session_error_signals
        };
        // Never infer "testing_debug" from error presence alone; leave unmapped sessions unclassified.
        info.archetype = category_map
            .get(sid)
            .and_then(|c| archetype_from_category(c))
            .map(str::to_string)
            .unwrap_or_else(|| "unclassified".to_string());
    }

    // Models observed per session, preferring model_usage rows when present.
    let session_models: HashMap<String, Vec<String>> = sessions
        .iter()
        .map(|(sid, info)| {
            let mut models: Vec<String> = info.usage.iter().map(|u| u.model.clone()).collect();
            models.sort();
            models.dedup();
            if models.is_empty() {
                models.push(info.primary_model.clone());
            }
            (sid.clone(), models)
        })
        .collect();

    // Linked environments by (harness, normalized model) through source session.
    let mut env_links: HashMap<(String, String), Vec<i64>> = HashMap::new();
    if table_exists(conn, "environments") {
        let mut stmt = conn.prepare(
            "SELECT e.id, s.id, s.source_name, s.primary_model
             FROM environments e
             JOIN sessions s ON s.id = e.source_session_id
             ORDER BY e.id ASC",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        for row in rows {
            let (env_id, sid, harness, primary_model) = row?;
            let models = session_models
                .get(&sid)
                .cloned()
                .unwrap_or_else(|| vec![normalize_model(primary_model.as_deref())]);
            for model in models {
                let key = (harness.clone(), model);
                let list = env_links.entry(key).or_default();
                if !list.contains(&env_id) {
                    list.push(env_id);
                }
            }
        }
    }

    // Aggregate cells.
    struct Acc {
        sessions: i64,
        tool_calls: i64,
        error_events: i64,
        repeat_sessions: i64,
        cost: f64,
        tokens: Vec<f64>,
        tool_cov_sessions: i64,
        token_cov_sessions: i64,
        multi_model_sessions: i64,
    }
    let date_filtered = from.is_some() || to.is_some();
    let mut cells: BTreeMap<(String, String, String), Acc> = BTreeMap::new();
    for info in sessions.values() {
        // Determine per-model usage contributions for this session, scoped by
        // model_usage.day when usage rows exist, else by sessions.started_at.
        let model_entries: Vec<(String, i64, f64)> = if !info.usage.is_empty() {
            let mut by_model: BTreeMap<String, (i64, f64)> = BTreeMap::new();
            for usage in &info.usage {
                if date_filtered && !day_in_range(&usage.day, from, to) {
                    continue;
                }
                let entry = by_model.entry(usage.model.clone()).or_insert((0, 0.0));
                entry.0 += usage.tokens;
                entry.1 += usage.cost;
            }
            if by_model.is_empty() {
                continue;
            }
            by_model
                .into_iter()
                .map(|(model, (tokens, cost))| (model, tokens, cost))
                .collect()
        } else {
            if date_filtered {
                let started_ok = info
                    .started_at
                    .as_deref()
                    .map(|started| day_in_range(started, from, to))
                    .unwrap_or(false);
                if !started_ok {
                    continue;
                }
            }
            vec![(info.primary_model.clone(), info.tokens, info.cost)]
        };

        let multi_model_session = model_entries.len() > 1;
        for (model, tokens, cost) in model_entries {
            let key = (info.harness.clone(), model, info.archetype.clone());
            let acc = cells.entry(key).or_insert_with(|| Acc {
                sessions: 0,
                tool_calls: 0,
                error_events: 0,
                repeat_sessions: 0,
                cost: 0.0,
                tokens: Vec::new(),
                tool_cov_sessions: 0,
                token_cov_sessions: 0,
                multi_model_sessions: 0,
            });
            acc.sessions += 1;
            if multi_model_session {
                // Session-level tool/error counts cannot be split per model
                // without double counting. Attribute only model-scoped
                // tokens/cost and mark the cell non-comparable for operational
                // metrics.
                acc.multi_model_sessions += 1;
            } else {
                acc.tool_calls += info.tool_calls;
                acc.error_events += info.error_events;
            }
            acc.cost += cost;
            acc.tokens.push(tokens as f64);
            if info.retries_or_corrections > 0 {
                acc.repeat_sessions += 1;
            }
            let tool_ok = if info.tool_calls == 0 && info.tool_uses == 0 {
                true
            } else {
                info.tool_results > 0
            };
            if tool_ok {
                acc.tool_cov_sessions += 1;
            }
            if tokens > 0 {
                acc.token_cov_sessions += 1;
            }
        }
    }
    let mut out_cells = Vec::new();
    for ((harness, model, archetype), acc) in cells {
        let sessions = acc.sessions.max(1) as f64;
        let tool_result_coverage = (acc.tool_cov_sessions as f64 / sessions).clamp(0.0, 1.0);
        let token_coverage = (acc.token_cov_sessions as f64 / sessions).clamp(0.0, 1.0);
        let telemetry_coverage = tool_result_coverage.min(token_coverage);
        let mut caveats = Vec::new();
        if acc.sessions < min_sessions {
            caveats.push(format!(
                "only {} session(s); minimum comparable cohort is {}",
                acc.sessions, min_sessions
            ));
        }
        if telemetry_coverage < 0.80 {
            caveats.push(format!(
                "telemetry coverage {:.0}% is below the 80% comparability threshold",
                telemetry_coverage * 100.0
            ));
        }
        if acc.multi_model_sessions > 0 {
            caveats.push(
                "Multi-model sessions excluded from per-model tool/error attribution to avoid \
                 double counting"
                    .to_string(),
            );
        }
        let comparable = acc.sessions >= min_sessions
            && telemetry_coverage >= 0.80
            && acc.multi_model_sessions == 0;
        let linked = env_links
            .get(&(harness.clone(), model.clone()))
            .cloned()
            .unwrap_or_default();
        out_cells.push(HarnessAttributionCell {
            harness,
            model,
            archetype,
            sessions: acc.sessions,
            tool_calls: acc.tool_calls,
            error_events: acc.error_events,
            errors_per_100_tool_calls: if acc.tool_calls > 0 {
                acc.error_events as f64 / acc.tool_calls as f64 * 100.0
            } else {
                0.0
            },
            repeat_edit_or_retry_sessions: acc.repeat_sessions,
            estimated_cost_usd: acc.cost,
            median_tokens_per_session: median_f64(&acc.tokens),
            telemetry_coverage,
            tool_result_coverage,
            token_coverage,
            comparable,
            caveat: if caveats.is_empty() {
                None
            } else {
                Some(caveats.join("; "))
            },
            linked_environment_ids: linked,
        });
    }
    Ok(HarnessAttributionResponse {
        generated_at: now_rfc3339(),
        from: from.map(str::to_string),
        to: to.map(str::to_string),
        project_id,
        min_sessions,
        cells: out_cells,
        notes: vec![
            "Cells group historical sessions by harness (source_name), normalized model, and deterministic primary archetype. Sessions without a mapped task category remain 'unclassified' rather than being inferred as debugging from error counts.".to_string(),
            "Cohorts with fewer sessions than min_sessions or telemetry coverage below 80% are marked non-comparable to prevent false cross-harness rankings and Simpson's-paradox traps.".to_string(),
            "linked_environment_ids are discovered environments matching the same (harness, model) through their source session.".to_string(),
            "Error counts use one consistent source per session (tool_calls errors when present, else events.is_error, else sessions.error_signals) to avoid double-counting.".to_string(),
            "Sessions with model_usage rows are attributed per (harness, model) using model_usage tokens, cost, and day; sessions.primary_model is used only when no model_usage rows exist. Multi-model sessions do not duplicate session-level tool/error counts into each model cell; affected cells are marked non-comparable.".to_string(),
            "Historical attribution is observational and does not establish causal harness quality; Palinex Arena runs measure the Palinex harness and its configured models, not Claude Code, Cursor, or other external harnesses.".to_string(),
        ],
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::Connection;

    fn test_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        for sql in [
            include_str!("../../migrations/001_initial.sql"),
            include_str!("../../migrations/004_telemetry_integrity.sql"),
            include_str!("../../migrations/007_benchmarks_arena.sql"),
            include_str!("../../migrations/008_environments_lab.sql"),
            include_str!("../../migrations/010_executable_benchmarks.sql"),
        ] {
            conn.execute_batch(sql).unwrap();
        }
        crate::database::ensure_environment_execution_columns(&conn).unwrap();
        conn
    }

    #[test]
    fn attribution_marks_low_coverage_cohorts_non_comparable_and_links_environments() {
        let conn = test_conn();
        for (sid, harness, model, tokens, errs) in [
            ("good-1", "claude_code", "Claude-Sonnet-4-5", 1000, 0),
            ("good-2", "claude_code", "claude-sonnet-4-5", 3000, 0),
            ("low-1", "codex_cli", "gpt-5", 0, 0),
            ("low-2", "codex_cli", "gpt-5", 0, 0),
        ] {
            conn.execute(
                "INSERT INTO sessions (id, source_name, primary_model, started_at, input_tokens, output_tokens, tool_call_count, error_signals)
                 VALUES (?1, ?2, ?3, '2026-01-01T10:00:00Z', ?4, 0, 1, ?5)",
                params![sid, harness, model, tokens, errs],
            )
            .unwrap();
        }
        for sid in ["good-1", "good-2"] {
            conn.execute(
                "INSERT INTO events (session_id, seq, timestamp, role, event_type, content) VALUES (?1,1,'2026-01-01T10:00:01Z','assistant','tool_use','{}')",
                params![sid],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO events (session_id, seq, timestamp, role, event_type, content, is_error) VALUES (?1,2,'2026-01-01T10:00:02Z','tool','tool_result','ok',0)",
                params![sid],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO tool_calls (session_id, event_seq, tool_name, is_error, timestamp) VALUES (?1,1,'Read',0,'2026-01-01T10:00:01Z')",
                params![sid],
            )
            .unwrap();
        }
        for sid in ["low-1", "low-2"] {
            conn.execute(
                "INSERT INTO tool_calls (session_id, event_seq, tool_name, is_error, timestamp) VALUES (?1,1,'Read',0,'2026-01-01T10:00:01Z')",
                params![sid],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO environments (
                name, origin, source_session_id, readiness_json, spec_json, checklist_json,
                status, docker_available, created_at, updated_at
             ) VALUES ('env-good', 'reconstructed', 'good-1', '{}', '{}', '[]', 'candidate', 0,
                       '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        let env_id = conn.last_insert_rowid();
        let response = get_harness_attribution(&conn, None, None, None, 2).unwrap();
        let good = response
            .cells
            .iter()
            .find(|c| c.harness == "claude_code")
            .unwrap();
        assert_eq!(good.model, "claude-sonnet-4-5");
        assert_eq!(good.sessions, 2);
        assert!(good.telemetry_coverage >= 0.99);
        assert!(good.comparable);
        assert!(good.caveat.is_none());
        assert_eq!(good.linked_environment_ids, vec![env_id]);
        assert!(good.median_tokens_per_session >= 0.0);
        let low = response
            .cells
            .iter()
            .find(|c| c.harness == "codex_cli")
            .unwrap();
        assert!(!low.comparable);
        assert!(low.telemetry_coverage < 0.80);
        assert!(low
            .caveat
            .as_deref()
            .unwrap_or("")
            .contains("telemetry coverage"));
        assert!(low.linked_environment_ids.is_empty());
        assert!(!response.notes.is_empty());
    }

    #[test]
    fn min_sessions_marks_small_cohort_non_comparable() {
        let conn = test_conn();
        conn.execute(
            "INSERT INTO sessions (id, source_name, primary_model, started_at, input_tokens, tool_call_count) VALUES ('one','claude_code','gpt-5','2026-01-01T10:00:00Z',10,0)",
            [],
        )
        .unwrap();
        let response = get_harness_attribution(&conn, None, None, None, 5).unwrap();
        let cell = &response.cells[0];
        assert!(!cell.comparable);
        assert!(cell
            .caveat
            .as_deref()
            .unwrap_or("")
            .contains("minimum comparable cohort"));
    }

    #[test]
    fn errors_use_single_source_without_double_counting() {
        let conn = test_conn();
        // tool_calls exist: 1 error out of 2 calls wins over events and error_signals.
        conn.execute(
            "INSERT INTO sessions (id, source_name, primary_model, started_at, input_tokens, tool_call_count, error_signals)
             VALUES ('tc','claude_code','gpt-5','2026-01-01T10:00:00Z',10,2,4)",
            [],
        )
        .unwrap();
        for seq in 1..=3 {
            conn.execute(
                "INSERT INTO events (session_id, seq, timestamp, role, event_type, content, is_error)
                 VALUES ('tc',?1,'2026-01-01T10:00:0' || ?1 || 'Z','tool','tool_result','err',1)",
                params![seq],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO tool_calls (session_id, event_seq, tool_name, is_error, timestamp)
             VALUES ('tc',1,'Read',1,'2026-01-01T10:00:01Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO tool_calls (session_id, event_seq, tool_name, is_error, timestamp)
             VALUES ('tc',2,'Read',0,'2026-01-01T10:00:02Z')",
            [],
        )
        .unwrap();

        // No tool_calls: events.is_error wins over error_signals.
        conn.execute(
            "INSERT INTO sessions (id, source_name, primary_model, started_at, input_tokens, tool_call_count, error_signals)
             VALUES ('ev','codex_cli','gpt-5','2026-01-01T10:00:00Z',10,0,7)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events (session_id, seq, timestamp, role, event_type, content, is_error)
             VALUES ('ev',1,'2026-01-01T10:00:01Z','tool','tool_result','err',1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events (session_id, seq, timestamp, role, event_type, content, is_error)
             VALUES ('ev',2,'2026-01-01T10:00:02Z','tool','tool_result','ok',0)",
            [],
        )
        .unwrap();

        // No tool_calls and no events: sessions.error_signals fallback.
        conn.execute(
            "INSERT INTO sessions (id, source_name, primary_model, started_at, input_tokens, tool_call_count, error_signals)
             VALUES ('sig','opencode','gpt-5','2026-01-01T10:00:00Z',10,0,3)",
            [],
        )
        .unwrap();

        let response = get_harness_attribution(&conn, None, None, None, 1).unwrap();
        let tc = response
            .cells
            .iter()
            .find(|c| c.harness == "claude_code")
            .unwrap();
        assert_eq!(tc.tool_calls, 2);
        assert_eq!(tc.error_events, 1);
        assert!((tc.errors_per_100_tool_calls - 50.0).abs() < 1e-6);
        let ev = response
            .cells
            .iter()
            .find(|c| c.harness == "codex_cli")
            .unwrap();
        assert_eq!(ev.error_events, 1);
        let sig = response
            .cells
            .iter()
            .find(|c| c.harness == "opencode")
            .unwrap();
        assert_eq!(sig.error_events, 3);
    }

    #[test]
    fn uncategorized_sessions_are_not_inferred_as_testing_debug() {
        let conn = test_conn();
        conn.execute(
            "INSERT INTO sessions (id, source_name, primary_model, started_at, input_tokens, tool_call_count, error_signals)
             VALUES ('err-sess','claude_code','gpt-5','2026-01-01T10:00:00Z',100,3,2)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events (session_id, seq, timestamp, role, event_type, content, is_error)
             VALUES ('err-sess',1,'2026-01-01T10:00:01Z','tool','tool_result','err',1)",
            [],
        )
        .unwrap();
        let response = get_harness_attribution(&conn, None, None, None, 1).unwrap();
        assert_eq!(response.cells.len(), 1);
        assert_eq!(response.cells[0].archetype, "unclassified");
        assert!(response
            .cells
            .iter()
            .all(|c| c.archetype != "testing_debug"));
    }

    #[test]
    fn multi_model_sessions_split_usage_cost_and_date_scope_by_model_usage() {
        let conn = test_conn();
        conn.execute(
            "INSERT INTO sessions (id, source_name, primary_model, started_at, input_tokens, output_tokens, estimated_cost_usd)
             VALUES ('multi-1','claude_code','claude-sonnet-4-5','2026-01-01T10:00:00Z',9999,0,99.0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO model_usage (session_id, model, day, input_tokens, output_tokens, estimated_cost_usd)
             VALUES ('multi-1','claude-sonnet-4-5','2026-01-01',100,50,1.5)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO model_usage (session_id, model, day, input_tokens, output_tokens, estimated_cost_usd)
             VALUES ('multi-1','gpt-5','2026-01-02',300,100,2.0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, source_name, primary_model, started_at, input_tokens, output_tokens, estimated_cost_usd)
             VALUES ('single-1','claude_code','gpt-5','2026-01-01T10:00:00Z',1000,0,5.0)",
            [],
        )
        .unwrap();

        let response = get_harness_attribution(&conn, None, None, None, 1).unwrap();
        let claude = response
            .cells
            .iter()
            .find(|c| c.model == "claude-sonnet-4-5")
            .unwrap();
        assert_eq!(claude.sessions, 1);
        assert!((claude.estimated_cost_usd - 1.5).abs() < 1e-6);
        assert!((claude.median_tokens_per_session - 150.0).abs() < 1e-6);

        let gpt = response.cells.iter().find(|c| c.model == "gpt-5").unwrap();
        assert_eq!(gpt.sessions, 2);
        assert!((gpt.estimated_cost_usd - 7.0).abs() < 1e-6);
        assert!((gpt.median_tokens_per_session - 700.0).abs() < 1e-6);

        // Date scoping uses model_usage.day for sessions with model_usage rows.
        let day2 = get_harness_attribution(&conn, Some("2026-01-02"), Some("2026-01-02"), None, 1)
            .unwrap();
        assert_eq!(day2.cells.len(), 1);
        assert_eq!(day2.cells[0].model, "gpt-5");
        assert_eq!(day2.cells[0].sessions, 1);
        assert!((day2.cells[0].estimated_cost_usd - 2.0).abs() < 1e-6);
        assert!((day2.cells[0].median_tokens_per_session - 400.0).abs() < 1e-6);
    }

    #[test]
    fn multi_model_session_operational_counts_are_not_double_counted() {
        let conn = test_conn();
        conn.execute(
            "INSERT INTO sessions (id, source_name, primary_model, started_at, input_tokens, output_tokens, tool_call_count, error_signals)
             VALUES ('multi-ops','claude_code','claude-sonnet-4-5','2026-01-01T10:00:00Z',100000,0,100,4)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO model_usage (session_id, model, day, input_tokens, output_tokens, estimated_cost_usd)
             VALUES ('multi-ops','claude-sonnet-4-5','2026-01-01',80000,0,1.0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO model_usage (session_id, model, day, input_tokens, output_tokens, estimated_cost_usd)
             VALUES ('multi-ops','gpt-5','2026-01-01',20000,0,0.5)",
            [],
        )
        .unwrap();
        let response = get_harness_attribution(&conn, None, None, None, 1).unwrap();
        assert_eq!(response.cells.len(), 2);
        let claude = response
            .cells
            .iter()
            .find(|c| c.model == "claude-sonnet-4-5")
            .unwrap();
        let gpt = response.cells.iter().find(|c| c.model == "gpt-5").unwrap();
        assert_eq!(claude.sessions, 1);
        assert_eq!(gpt.sessions, 1);
        assert!((claude.median_tokens_per_session - 80000.0).abs() < 1e-6);
        assert!((gpt.median_tokens_per_session - 20000.0).abs() < 1e-6);
        assert!((claude.estimated_cost_usd - 1.0).abs() < 1e-6);
        assert!((gpt.estimated_cost_usd - 0.5).abs() < 1e-6);
        let combined_tool_calls = claude.tool_calls + gpt.tool_calls;
        let combined_errors = claude.error_events + gpt.error_events;
        assert_eq!(combined_tool_calls, 0);
        assert_eq!(combined_errors, 0);
        assert_ne!(combined_tool_calls, 200);
        assert_ne!(combined_errors, 8);
        for cell in [claude, gpt] {
            assert!(!cell.comparable);
            assert!(cell
                .caveat
                .as_deref()
                .unwrap_or("")
                .contains("Multi-model sessions excluded from per-model tool/error attribution"));
        }
    }

    #[test]
    fn repeated_content_is_not_counted_as_retry_or_correction() {
        let conn = test_conn();
        conn.execute(
            "INSERT INTO sessions (id, source_name, primary_model, started_at, input_tokens)
             VALUES ('rep','claude_code','gpt-5','2026-01-01T10:00:00Z',10)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_intervention_metrics (
                session_id, repeated_content, candidate_retries, candidate_corrections,
                classification_version, updated_at
             ) VALUES ('rep', 3, 0, 0, 'test', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        let response = get_harness_attribution(&conn, None, None, None, 1).unwrap();
        assert_eq!(response.cells[0].repeat_edit_or_retry_sessions, 0);

        conn.execute(
            "UPDATE session_intervention_metrics SET candidate_corrections = 1 WHERE session_id = 'rep'",
            [],
        )
        .unwrap();
        let response = get_harness_attribution(&conn, None, None, None, 1).unwrap();
        assert_eq!(response.cells[0].repeat_edit_or_retry_sessions, 1);
    }
}
