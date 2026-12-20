use anyhow::Result;
use rusqlite::{params, Connection};
use serde::Serialize;

#[derive(Debug, Serialize)]
pub struct DataQualityResponse {
    pub indexed_sessions: i64,
    pub associated_sessions: i64,
    pub unassociated_sessions: i64,
    pub missing_timestamps: i64,
    pub unknown_models: i64,
    pub sessions_missing_token_usage: i64,
    pub sessions_without_model_usage: i64,
    pub sessions_zero_token_with_model: i64,
    pub sessions_missing_tool_telemetry: i64,
    pub parsing_failures: i64,
    pub earliest_activity: Option<String>,
    pub latest_activity: Option<String>,
    pub last_completed_scan: Option<String>,
    pub sources: Vec<SourceQuality>,
    pub issues: Vec<ScanIssue>,
}

#[derive(Debug, Serialize)]
pub struct SourceQuality {
    pub name: String,
    pub display_name: String,
    pub detected: bool,
    pub sessions: i64,
    pub associated_sessions: i64,
    pub unassociated_sessions: i64,
    pub missing_timestamps: i64,
    pub unknown_models: i64,
    pub sessions_missing_token_usage: i64,
    pub sessions_missing_tool_telemetry: i64,
    pub earliest_activity: Option<String>,
    pub latest_activity: Option<String>,
    pub last_scanned_at: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ScanIssue {
    pub source_name: Option<String>,
    pub message: String,
    pub created_at: String,
}

const UNKNOWN_MODEL_SQL: &str =
    "(s.primary_model IS NULL OR s.primary_model = '' OR s.primary_model = 'unknown' OR s.primary_model = '<synthetic>')";

fn min_ts(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if a <= b { a } else { b }),
        (a, b) => a.or(b),
    }
}

fn max_ts(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (Some(a), Some(b)) => Some(if a >= b { a } else { b }),
        (a, b) => a.or(b),
    }
}

pub fn get_data_quality(conn: &Connection) -> Result<DataQualityResponse> {
    let (
        indexed_sessions,
        associated_sessions,
        missing_timestamps,
        unknown_models,
        sessions_missing_token_usage,
        sessions_without_model_usage,
        sessions_zero_token_with_model,
        sessions_missing_tool_telemetry,
        earliest_activity,
        latest_activity,
    ) = conn.query_row(
        &format!(
            "SELECT
                COUNT(*),
                COALESCE(SUM(CASE WHEN s.project_id IS NOT NULL THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN s.started_at IS NULL OR s.started_at = '' THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN {UNKNOWN_MODEL_SQL} THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN (s.input_tokens + s.output_tokens + s.cache_read_tokens + s.cache_write_tokens) = 0 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN NOT EXISTS (SELECT 1 FROM model_usage mu WHERE mu.session_id = s.id) THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN EXISTS (SELECT 1 FROM model_usage mu WHERE mu.session_id = s.id)
                                  AND (s.input_tokens + s.output_tokens + s.cache_read_tokens + s.cache_write_tokens) = 0 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN s.tool_call_count = 0
                                  AND NOT EXISTS (SELECT 1 FROM tool_calls tc WHERE tc.session_id = s.id) THEN 1 ELSE 0 END), 0),
                MIN(CASE WHEN s.started_at IS NOT NULL AND s.started_at >= '2020-01-01' THEN s.started_at END),
                MAX(CASE WHEN s.started_at IS NOT NULL AND s.started_at >= '2020-01-01' THEN
                    CASE WHEN COALESCE(s.ended_at, '') > s.started_at AND s.ended_at >= '2020-01-01'
                         THEN s.ended_at ELSE s.started_at END END)
             FROM sessions s"
        ),
        [],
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
                r.get(8)?,
                r.get(9)?,
            ))
        },
    )?;
    let unassociated_sessions = indexed_sessions - associated_sessions;

    // Activity bounds include event time: a session that is still writing
    // events has later activity than its start time.
    let (event_min, event_max): (Option<String>, Option<String>) = conn.query_row(
        "SELECT MIN(timestamp), MAX(timestamp) FROM events
         WHERE timestamp IS NOT NULL AND timestamp >= '2020-01-01'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let earliest_activity = min_ts(earliest_activity, event_min);
    let latest_activity = max_ts(latest_activity, event_max);

    let parsing_failures: i64 =
        conn.query_row("SELECT COUNT(*) FROM scan_issues", [], |r| r.get(0))?;
    let last_completed_scan: Option<String> =
        conn.query_row("SELECT MAX(last_scanned_at) FROM sources", [], |r| r.get(0))?;

    let mut source_stmt = conn.prepare(&format!(
        "SELECT
            src.name,
            src.detected,
            src.last_scanned_at,
            COUNT(s.id),
            COALESCE(SUM(CASE WHEN s.id IS NOT NULL AND s.project_id IS NOT NULL THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN s.id IS NOT NULL AND (s.started_at IS NULL OR s.started_at = '') THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN s.id IS NOT NULL AND {UNKNOWN_MODEL_SQL} THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN s.id IS NOT NULL AND (s.input_tokens + s.output_tokens + s.cache_read_tokens + s.cache_write_tokens) = 0 THEN 1 ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN s.id IS NOT NULL AND s.tool_call_count = 0
                              AND NOT EXISTS (SELECT 1 FROM tool_calls tc WHERE tc.session_id = s.id) THEN 1 ELSE 0 END), 0),
            MIN(CASE WHEN s.id IS NOT NULL AND s.started_at IS NOT NULL AND s.started_at >= '2020-01-01' THEN s.started_at END),
            MAX(CASE WHEN s.id IS NOT NULL AND s.started_at IS NOT NULL AND s.started_at >= '2020-01-01' THEN
                CASE WHEN COALESCE(s.ended_at, '') > s.started_at AND s.ended_at >= '2020-01-01'
                     THEN s.ended_at ELSE s.started_at END END),
            (SELECT MIN(e.timestamp) FROM events e JOIN sessions es ON es.id = e.session_id
             WHERE es.source_name = src.name AND e.timestamp >= '2020-01-01'),
            (SELECT MAX(e.timestamp) FROM events e JOIN sessions es ON es.id = e.session_id
             WHERE es.source_name = src.name AND e.timestamp >= '2020-01-01')
         FROM sources src
         LEFT JOIN sessions s ON s.source_name = src.name
         GROUP BY src.name
         ORDER BY src.name"
    ))?;
    let sources = source_stmt
        .query_map([], |r| {
            let name: String = r.get(0)?;
            let sessions: i64 = r.get(3)?;
            let associated: i64 = r.get(4)?;
            let earliest = min_ts(r.get(9)?, r.get(11)?);
            let latest = max_ts(r.get(10)?, r.get(12)?);
            Ok(SourceQuality {
                display_name: crate::discovery::display_name_for(&name),
                name,
                detected: r.get::<_, i64>(1)? != 0,
                last_scanned_at: r.get(2)?,
                sessions,
                associated_sessions: associated,
                unassociated_sessions: sessions - associated,
                missing_timestamps: r.get(5)?,
                unknown_models: r.get(6)?,
                sessions_missing_token_usage: r.get(7)?,
                sessions_missing_tool_telemetry: r.get(8)?,
                earliest_activity: earliest,
                latest_activity: latest,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut issue_stmt = conn.prepare(
        "SELECT source_name, message, created_at FROM scan_issues ORDER BY id DESC LIMIT 20",
    )?;
    let issues = issue_stmt
        .query_map([], |r| {
            Ok(ScanIssue {
                source_name: r.get(0)?,
                message: r.get(1)?,
                created_at: r.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(DataQualityResponse {
        indexed_sessions,
        associated_sessions,
        unassociated_sessions,
        missing_timestamps,
        unknown_models,
        sessions_missing_token_usage,
        sessions_without_model_usage,
        sessions_zero_token_with_model,
        sessions_missing_tool_telemetry,
        parsing_failures,
        earliest_activity,
        latest_activity,
        last_completed_scan,
        sources,
        issues,
    })
}

#[allow(dead_code)]
pub fn record_scan_issue(
    conn: &Connection,
    source_name: Option<&str>,
    file_path: Option<&str>,
    message: &str,
) -> Result<()> {
    conn.execute(
        "INSERT INTO scan_issues (source_name, file_path, message, created_at) VALUES (?1, ?2, ?3, ?4)",
        params![source_name, file_path, message, chrono::Utc::now().to_rfc3339()],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::memory_db;

    #[test]
    fn reports_missing_metadata_and_incomplete_telemetry() {
        let conn = memory_db();
        conn.execute("INSERT INTO sources (name, root_path, detected, last_scanned_at) VALUES ('claude_code','/tmp/synthetic',1,'2026-07-01T10:00:00Z')", []).unwrap();
        conn.execute("INSERT INTO sources (name, root_path, detected, last_scanned_at) VALUES ('pi','/tmp/synthetic-pi',0,NULL)", []).unwrap();
        conn.execute("INSERT INTO projects (id,name,root_path,created_at,updated_at) VALUES (1,'p','/tmp/synthetic/p','2026-01-01','2026-01-01')", []).unwrap();
        conn.execute(
            "INSERT INTO sessions (id, source_name, project_id, title, primary_model, started_at, input_tokens, output_tokens, tool_call_count) VALUES ('assoc','claude_code',1,'A','claude-opus-5-5','2026-07-01T10:00:00Z',100,20,1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, source_name, title, primary_model, started_at, input_tokens, output_tokens, tool_call_count) VALUES ('unassoc','claude_code','B','unknown','2026-07-02T10:00:00Z',0,0,0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, source_name, title, primary_model, started_at) VALUES ('undated','claude_code','C','gemini-2.5-pro',NULL)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO model_usage (session_id, model, day, input_tokens, output_tokens, turns, estimated_cost_usd) VALUES ('assoc','claude-opus-5-5','2026-07-01',100,20,1,0.1)",
            [],
        )
        .unwrap();
        conn.execute("INSERT INTO scan_issues (source_name, message, created_at) VALUES ('claude_code','synthetic parse failure','2026-07-03T00:00:00Z')", []).unwrap();

        let q = get_data_quality(&conn).unwrap();
        assert_eq!(q.indexed_sessions, 3);
        assert_eq!(q.associated_sessions, 1);
        assert_eq!(q.unassociated_sessions, 2);
        assert_eq!(q.missing_timestamps, 1);
        assert_eq!(q.unknown_models, 1);
        assert_eq!(q.sessions_missing_token_usage, 2);
        assert_eq!(q.sessions_without_model_usage, 2);
        assert_eq!(q.sessions_zero_token_with_model, 0);
        assert_eq!(q.sessions_missing_tool_telemetry, 2);
        assert_eq!(q.parsing_failures, 1);
        assert_eq!(q.earliest_activity.as_deref(), Some("2026-07-01T10:00:00Z"));
        assert_eq!(q.latest_activity.as_deref(), Some("2026-07-02T10:00:00Z"));
        assert_eq!(q.sources.len(), 2);
        let claude = q.sources.iter().find(|s| s.name == "claude_code").unwrap();
        assert_eq!(claude.sessions, 3);
        let pi = q.sources.iter().find(|s| s.name == "pi").unwrap();
        assert_eq!(pi.sessions, 0);
        assert_eq!(pi.missing_timestamps, 0);
        assert_eq!(pi.unknown_models, 0);
        assert_eq!(pi.sessions_missing_token_usage, 0);
        assert_eq!(pi.sessions_missing_tool_telemetry, 0);
        assert_eq!(q.issues.len(), 1);
    }
}
