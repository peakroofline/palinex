//! Bounded active-time accounting and workflow-efficiency analytics.
//!
//! Active time is estimated from consecutive event timestamp gaps per session,
//! capped at an idle-gap limit so multi-day idle periods cannot inflate totals.
//! Overlapping intervals across concurrent sessions are merged into a single
//! developer-active timeline so parallel agent work is not double-counted as
//! human wall-clock time. All values are derived from observed telemetry and
//! are not measurements of human labor.

use anyhow::Result;
use chrono::{DateTime, NaiveDate, NaiveDateTime, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

pub const DEFAULT_CAP_SECS: i64 = 120;
pub const MIN_CAP_SECS: i64 = 30;
pub const MAX_CAP_SECS: i64 = 600;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityProjectBreakdown {
    pub project_id: Option<i64>,
    pub project_name: String,
    pub sessions: i64,
    pub agent_activity_secs: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivitySourceBreakdown {
    pub source: String,
    pub sessions: i64,
    pub agent_activity_secs: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityMetricsResponse {
    pub generated_at: String,
    pub from: Option<String>,
    pub to: Option<String>,
    pub project_id: Option<i64>,
    pub cap_secs: i64,
    pub total_agent_activity_secs: f64,
    pub developer_active_secs: f64,
    pub parallel_activity_secs: f64,
    pub active_time_at_60s: f64,
    pub active_time_at_120s: f64,
    pub active_time_at_300s: f64,
    pub sensitivity_warning: bool,
    pub sensitivity_explanation: Option<String>,
    pub median_time_to_first_edit_secs: f64,
    pub median_recovery_after_error_secs: f64,
    pub median_tools_before_first_edit: f64,
    pub resumed_after_interruption_sessions: i64,
    pub timestamp_coverage: f64,
    pub sessions_in_scope: i64,
    pub sessions_with_valid_timestamps: i64,
    pub by_project: Vec<ActivityProjectBreakdown>,
    pub by_source: Vec<ActivitySourceBreakdown>,
    pub notes: Vec<String>,
}

struct LoadedEvent {
    ts: Option<i64>,
    event_type: String,
    tool_name: Option<String>,
    is_error: bool,
    seq: i64,
}

struct SessionData {
    id: String,
    source_name: String,
    project_id: Option<i64>,
    started_at: Option<String>,
    events: Vec<LoadedEvent>,
}

fn table_exists(conn: &Connection, name: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1 LIMIT 1",
        params![name],
        |_| Ok(()),
    )
    .is_ok()
}

fn parse_bound_day(raw: &str) -> Option<NaiveDate> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(day) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        return Some(day);
    }
    let prefix = trimmed.get(..10)?;
    NaiveDate::parse_from_str(prefix, "%Y-%m-%d").ok()
}

pub(crate) fn parse_timestamp_secs(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
        return Some(dt.timestamp());
    }
    for fmt in [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%S%.f",
    ] {
        if let Ok(dt) = NaiveDateTime::parse_from_str(trimmed, fmt) {
            return Some(dt.and_utc().timestamp());
        }
    }
    if let Ok(day) = NaiveDate::parse_from_str(trimmed, "%Y-%m-%d") {
        return day.and_hms_opt(0, 0, 0).map(|dt| dt.and_utc().timestamp());
    }
    if let Ok(value) = trimmed.parse::<f64>() {
        if value.is_finite() && value > 0.0 {
            if value >= 1_000_000_000_000.0 {
                return Some((value / 1000.0) as i64);
            }
            return Some(value as i64);
        }
    }
    None
}

fn in_range(ts: i64, range_start: Option<i64>, range_end: Option<i64>) -> bool {
    range_start.is_none_or(|start| ts >= start) && range_end.is_none_or(|end| ts < end)
}

fn clip_interval(
    start: i64,
    end: i64,
    range_start: Option<i64>,
    range_end: Option<i64>,
) -> Option<(i64, i64)> {
    let clipped_start = range_start.map_or(start, |bound| start.max(bound));
    let clipped_end = range_end.map_or(end, |bound| end.min(bound));
    if clipped_end > clipped_start {
        Some((clipped_start, clipped_end))
    } else {
        None
    }
}

/// Build capped intervals from timestamps in event sequence order.
/// Negative deltas are ignored and do not advance the previous timestamp.
fn intervals_for_session(
    timestamps: &[i64],
    cap_secs: i64,
    range_start: Option<i64>,
    range_end: Option<i64>,
) -> Vec<(i64, i64)> {
    let mut intervals = Vec::new();
    let mut prev: Option<i64> = None;
    for &ts in timestamps {
        match prev {
            None => prev = Some(ts),
            Some(previous) => {
                let delta = ts - previous;
                if delta < 0 {
                    continue;
                }
                let capped = delta.min(cap_secs);
                if capped > 0 {
                    if let Some(interval) =
                        clip_interval(previous, previous + capped, range_start, range_end)
                    {
                        intervals.push(interval);
                    }
                }
                prev = Some(ts);
            }
        }
    }
    intervals
}

fn merged_duration(mut intervals: Vec<(i64, i64)>) -> i64 {
    if intervals.is_empty() {
        return 0;
    }
    intervals.sort_unstable();
    let mut total = 0i64;
    let (mut cur_start, mut cur_end) = intervals[0];
    for &(start, end) in &intervals[1..] {
        if start <= cur_end {
            if end > cur_end {
                cur_end = end;
            }
        } else {
            total += cur_end - cur_start;
            cur_start = start;
            cur_end = end;
        }
    }
    total += cur_end - cur_start;
    total
}

fn is_edit_tool(tool_name: &str) -> bool {
    let lower = tool_name.to_ascii_lowercase();
    lower.contains("edit")
        || lower.contains("write")
        || lower.contains("patch")
        || lower.contains("replace")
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

fn sensitivity_check(at60: f64, at120: f64, at300: f64) -> (bool, Option<String>) {
    let mut reasons = Vec::new();
    if at60 <= 0.0 {
        if at300 > 0.0 {
            reasons.push(format!(
                "300s cap yields {:.0}s of active time while 60s cap yields 0s",
                at300
            ));
        }
    } else {
        if at300 > at60 * 1.25 {
            reasons.push(format!(
                "300s cap exceeds 60s cap by {:.1}%",
                (at300 / at60 - 1.0) * 100.0
            ));
        }
        if ((at120 - at60).abs() / at60) > 0.25 {
            reasons.push(format!(
                "120s cap differs from 60s cap by {:.1}%",
                ((at120 - at60).abs() / at60) * 100.0
            ));
        }
    }
    if at120 > 0.0 && ((at300 - at120).abs() / at120) > 0.25 {
        reasons.push(format!(
            "300s cap differs from 120s cap by {:.1}%",
            ((at300 - at120).abs() / at120) * 100.0
        ));
    }
    if reasons.is_empty() {
        (false, None)
    } else {
        (
            true,
            Some(format!(
                "Estimated active time is sensitive to the idle-gap cap: merged active time is {:.0}s at 60s, {:.0}s at 120s, and {:.0}s at 300s ({}). Treat absolute active-time totals as approximate.",
                at60,
                at120,
                at300,
                reasons.join("; ")
            )),
        )
    }
}

/// Compute bounded active-time and workflow-efficiency analytics.
///
/// `from` and `to` are inclusive UTC calendar days (`YYYY-MM-DD`). Intervals are
/// clipped to that range when provided. `cap_secs` defaults to 120 and is
/// clamped to `30..=600`.
pub fn compute_activity_metrics(
    conn: &Connection,
    from: Option<&str>,
    to: Option<&str>,
    project_id: Option<i64>,
    cap_secs: Option<i64>,
) -> Result<ActivityMetricsResponse> {
    let cap_secs = cap_secs
        .unwrap_or(DEFAULT_CAP_SECS)
        .clamp(MIN_CAP_SECS, MAX_CAP_SECS);

    let has_identity = table_exists(conn, "project_identity");
    let project_clause = if has_identity {
        "(?1 IS NULL OR s.project_id = ?1 OR s.project_id IN (SELECT project_id FROM project_identity WHERE canonical_project_id = ?1))"
    } else {
        "(?1 IS NULL OR s.project_id = ?1)"
    };

    let session_sql = format!(
        "SELECT s.id, s.source_name, s.project_id, s.started_at
         FROM sessions s
         WHERE {project_clause}
         ORDER BY s.id ASC"
    );
    let mut sessions: BTreeMap<String, SessionData> = BTreeMap::new();
    {
        let mut stmt = conn.prepare(&session_sql)?;
        let rows = stmt.query_map(params![project_id], |r| {
            Ok(SessionData {
                id: r.get::<_, String>(0)?,
                source_name: r.get::<_, String>(1)?,
                project_id: r.get::<_, Option<i64>>(2)?,
                started_at: r.get::<_, Option<String>>(3)?,
                events: Vec::new(),
            })
        })?;
        for row in rows {
            let session = row?;
            sessions.insert(session.id.clone(), session);
        }
    }

    let events_sql = format!(
        "SELECT e.session_id, e.timestamp, e.event_type, e.tool_name, e.is_error, e.seq
         FROM events e
         JOIN sessions s ON s.id = e.session_id
         WHERE {project_clause}
         ORDER BY e.session_id ASC, e.seq ASC, e.id ASC"
    );
    {
        let mut stmt = conn.prepare(&events_sql)?;
        let rows = stmt.query_map(params![project_id], |r| {
            let raw_ts: Option<String> = r.get(1)?;
            Ok((
                r.get::<_, String>(0)?,
                LoadedEvent {
                    ts: raw_ts.as_deref().and_then(parse_timestamp_secs),
                    event_type: r.get::<_, String>(2)?,
                    tool_name: r.get::<_, Option<String>>(3)?,
                    is_error: r.get::<_, i64>(4)? != 0,
                    seq: r.get::<_, i64>(5)?,
                },
            ))
        })?;
        for row in rows {
            let (session_id, event) = row?;
            if let Some(session) = sessions.get_mut(&session_id) {
                session.events.push(event);
            }
        }
    }

    // Earliest interruption/continuation marker sequence per session. A
    // session only counts as resumed when a later event follows the marker.
    let mut interruption_marker_seqs: HashMap<String, i64> = HashMap::new();
    if table_exists(conn, "event_metadata") {
        let mut stmt = conn.prepare(
            "SELECT em.session_id, e.seq
             FROM event_metadata em
             JOIN events e ON e.id = em.event_id
             WHERE lower(COALESCE(em.interaction_intent, '')) IN ('interruption', 'continuation_request')",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (session_id, seq) = row?;
            interruption_marker_seqs
                .entry(session_id)
                .and_modify(|existing| *existing = (*existing).min(seq))
                .or_insert(seq);
        }
    }
    let mut metric_interrupted_sessions: HashSet<String> = HashSet::new();
    if table_exists(conn, "session_intervention_metrics") {
        let mut stmt = conn.prepare(
            "SELECT session_id FROM session_intervention_metrics
             WHERE COALESCE(interruptions, 0) > 0 OR COALESCE(continuation_requests, 0) > 0",
        )?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in rows {
            metric_interrupted_sessions.insert(row?);
        }
    }

    let mut project_names: HashMap<i64, String> = HashMap::new();
    if table_exists(conn, "projects") {
        let mut stmt = conn.prepare("SELECT id, name FROM projects")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (id, name) = row?;
            project_names.insert(id, name);
        }
    }
    let mut canonical_by_project: HashMap<i64, i64> = HashMap::new();
    if has_identity {
        let mut stmt =
            conn.prepare("SELECT project_id, canonical_project_id FROM project_identity")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (project, canonical) = row?;
            canonical_by_project.insert(project, canonical);
        }
    }

    let from_day = from.and_then(parse_bound_day);
    let to_day = to.and_then(parse_bound_day);
    let date_filtered = from_day.is_some() || to_day.is_some();
    let range_start = from_day
        .and_then(|day| day.and_hms_opt(0, 0, 0))
        .map(|dt| dt.and_utc().timestamp());
    let range_end = to_day
        .and_then(|day| day.succ_opt())
        .and_then(|day| day.and_hms_opt(0, 0, 0))
        .map(|dt| dt.and_utc().timestamp());

    struct ProjectAcc {
        project_id: Option<i64>,
        name: String,
        sessions: i64,
        activity: i64,
    }
    struct SourceAcc {
        sessions: i64,
        activity: i64,
    }

    let mut total_agent_activity: i64 = 0;
    let mut all_intervals: Vec<(i64, i64)> = Vec::new();
    let mut intervals_at_60: Vec<(i64, i64)> = Vec::new();
    let mut intervals_at_120: Vec<(i64, i64)> = Vec::new();
    let mut intervals_at_300: Vec<(i64, i64)> = Vec::new();
    let mut time_to_first_edit: Vec<f64> = Vec::new();
    let mut recovery_after_error: Vec<f64> = Vec::new();
    let mut tools_before_first_edit: Vec<f64> = Vec::new();
    let mut resumed_sessions: i64 = 0;
    let mut sessions_in_scope: i64 = 0;
    let mut sessions_with_two_ts: i64 = 0;
    let mut by_project: BTreeMap<Option<i64>, ProjectAcc> = BTreeMap::new();
    let mut by_source: BTreeMap<String, SourceAcc> = BTreeMap::new();

    for session in sessions.values() {
        let parsed: Vec<i64> = session.events.iter().filter_map(|event| event.ts).collect();

        let in_date_scope = if !date_filtered {
            true
        } else {
            let started_in_range = session
                .started_at
                .as_deref()
                .and_then(parse_bound_day)
                .map(|day| {
                    from_day.is_none_or(|start| day >= start) && to_day.is_none_or(|end| day <= end)
                })
                .unwrap_or(false);
            let has_timestamp_in_range = parsed
                .iter()
                .any(|&ts| in_range(ts, range_start, range_end));
            started_in_range || has_timestamp_in_range
        };
        if !in_date_scope {
            continue;
        }
        sessions_in_scope += 1;
        if parsed.len() >= 2 {
            sessions_with_two_ts += 1;
        }

        let session_intervals = intervals_for_session(&parsed, cap_secs, range_start, range_end);
        let session_activity: i64 = session_intervals.iter().map(|(s, e)| e - s).sum();
        total_agent_activity += session_activity;
        all_intervals.extend(session_intervals);

        intervals_at_60.extend(intervals_for_session(&parsed, 60, range_start, range_end));
        intervals_at_120.extend(intervals_for_session(&parsed, 120, range_start, range_end));
        intervals_at_300.extend(intervals_for_session(&parsed, 300, range_start, range_end));

        // Efficiency timings must stay inside the selected date window so a
        // date-scoped query never reports timings from another month.
        let scoped_events: Vec<&LoadedEvent> = session
            .events
            .iter()
            .filter(|event| {
                !date_filtered
                    || event
                        .ts
                        .is_some_and(|ts| in_range(ts, range_start, range_end))
            })
            .collect();

        // Time to first edit and tools before first edit.
        let first_timestamped_event = scoped_events.iter().filter_map(|event| event.ts).min();
        let mut tool_uses_before_edit: Option<i64> = None;
        let mut first_edit_gap: Option<i64> = None;
        let mut tool_use_count = 0i64;
        for event in scoped_events.iter().copied() {
            if event.event_type != "tool_use" {
                continue;
            }
            let is_edit = event
                .tool_name
                .as_deref()
                .map(is_edit_tool)
                .unwrap_or(false);
            if is_edit {
                if tool_uses_before_edit.is_none() {
                    tool_uses_before_edit = Some(tool_use_count);
                    if let (Some(edit_ts), Some(first_ts)) = (event.ts, first_timestamped_event) {
                        let gap = edit_ts - first_ts;
                        if gap >= 0 {
                            first_edit_gap = Some(gap);
                        }
                    }
                }
            } else if tool_uses_before_edit.is_none() {
                tool_use_count += 1;
            }
        }
        if let Some(count) = tool_uses_before_edit {
            tools_before_first_edit.push(count as f64);
            if let Some(gap) = first_edit_gap {
                time_to_first_edit.push(gap as f64);
            }
        }

        // Time to next successful action after first error (next non-error
        // tool result or edit). This is an action-level timing proxy, not
        // confirmation that a failing test was fixed.
        let mut recovery_gap: Option<i64> = None;
        if let Some(error_index) = scoped_events.iter().position(|event| event.is_error) {
            if let Some(error_ts) = scoped_events[error_index].ts {
                for event in scoped_events[error_index + 1..].iter().copied() {
                    let qualifies = (!event.is_error && event.event_type == "tool_result")
                        || (event.event_type == "tool_use"
                            && event
                                .tool_name
                                .as_deref()
                                .map(is_edit_tool)
                                .unwrap_or(false));
                    if qualifies {
                        if let Some(recovery_ts) = event.ts {
                            let gap = recovery_ts - error_ts;
                            if gap >= 0 {
                                recovery_gap = Some(gap);
                            }
                        }
                        break;
                    }
                }
            }
        }
        if let Some(gap) = recovery_gap {
            recovery_after_error.push(gap as f64);
        }

        let max_event_seq = session.events.iter().map(|event| event.seq).max();
        let resumed = if let Some(&marker_seq) = interruption_marker_seqs.get(&session.id) {
            max_event_seq.is_some_and(|max_seq| max_seq > marker_seq)
        } else if metric_interrupted_sessions.contains(&session.id) {
            let min_event_seq = session.events.iter().map(|event| event.seq).min();
            match (min_event_seq, max_event_seq) {
                (Some(min_seq), Some(max_seq)) => max_seq > min_seq,
                _ => false,
            }
        } else {
            false
        };
        if resumed {
            resumed_sessions += 1;
        }

        let canonical_id = session
            .project_id
            .map(|pid| *canonical_by_project.get(&pid).unwrap_or(&pid));
        let project_name = match canonical_id {
            Some(canonical) => project_names
                .get(&canonical)
                .or_else(|| session.project_id.and_then(|pid| project_names.get(&pid)))
                .cloned()
                .unwrap_or_else(|| format!("project #{canonical}")),
            None => "(unassociated)".to_string(),
        };
        let project_acc = by_project
            .entry(canonical_id)
            .or_insert_with(|| ProjectAcc {
                project_id: canonical_id,
                name: project_name,
                sessions: 0,
                activity: 0,
            });
        project_acc.sessions += 1;
        project_acc.activity += session_activity;

        let source_acc = by_source
            .entry(session.source_name.clone())
            .or_insert(SourceAcc {
                sessions: 0,
                activity: 0,
            });
        source_acc.sessions += 1;
        source_acc.activity += session_activity;
    }

    let total_agent_activity_secs = total_agent_activity as f64;
    let developer_active_secs = merged_duration(all_intervals) as f64;
    let parallel_activity_secs = (total_agent_activity_secs - developer_active_secs).max(0.0);
    let active_time_at_60s = merged_duration(intervals_at_60) as f64;
    let active_time_at_120s = merged_duration(intervals_at_120) as f64;
    let active_time_at_300s = merged_duration(intervals_at_300) as f64;
    let (sensitivity_warning, sensitivity_explanation) =
        sensitivity_check(active_time_at_60s, active_time_at_120s, active_time_at_300s);

    let mut project_rows: Vec<ActivityProjectBreakdown> = by_project
        .into_values()
        .map(|acc| ActivityProjectBreakdown {
            project_id: acc.project_id,
            project_name: acc.name,
            sessions: acc.sessions,
            agent_activity_secs: acc.activity as f64,
        })
        .collect();
    project_rows.sort_by(|a, b| {
        b.agent_activity_secs
            .total_cmp(&a.agent_activity_secs)
            .then_with(|| a.project_name.cmp(&b.project_name))
    });
    project_rows.truncate(10);

    let mut source_rows: Vec<ActivitySourceBreakdown> = by_source
        .into_iter()
        .map(|(source, acc)| ActivitySourceBreakdown {
            source,
            sessions: acc.sessions,
            agent_activity_secs: acc.activity as f64,
        })
        .collect();
    source_rows.sort_by(|a, b| {
        b.agent_activity_secs
            .total_cmp(&a.agent_activity_secs)
            .then_with(|| a.source.cmp(&b.source))
    });

    let timestamp_coverage = if sessions_in_scope > 0 {
        (sessions_with_two_ts as f64 / sessions_in_scope as f64).clamp(0.0, 1.0)
    } else {
        0.0
    };

    let mut notes = vec![
        "Estimated active time is observed agent activity derived from event timestamp gaps, not measured human labor or wall-clock working hours.".to_string(),
        format!(
            "Idle-gap cap is {}s (clamped {}..={}); each consecutive event gap within a session contributes at most the cap.",
            cap_secs, MIN_CAP_SECS, MAX_CAP_SECS
        ),
        "developer_active_secs merges overlapping intervals across concurrent sessions so parallel agent work is not double-counted as human wall-clock time; parallel_activity_secs is the overlap removed.".to_string(),
        "timestamp_coverage is the fraction of in-scope sessions with at least two valid parseable timestamps; missing or unparseable timestamps are excluded rather than imputed.".to_string(),
        "active_time_at_60s, active_time_at_120s, and active_time_at_300s report merged developer active time at alternative idle-gap caps for sensitivity checking.".to_string(),
        "resumed_after_interruption_sessions counts sessions where an interruption or continuation marker is followed by a later event (subsequent activity); sessions with an interruption but no follow-up activity are not counted.".to_string(),
        "median_recovery_after_error_secs reports 'Time to next successful action' after the first error (the next non-error tool result or edit); it is an action-level timing proxy, not confirmation that a failing test was fixed.".to_string(),
        "When from/to are provided, time-to-first-edit and time-to-next-successful-action metrics are clipped to events within the selected date window.".to_string(),
    ];
    if let Some(explanation) = &sensitivity_explanation {
        notes.push(explanation.clone());
    }

    Ok(ActivityMetricsResponse {
        generated_at: Utc::now().to_rfc3339(),
        from: from.map(str::to_string),
        to: to.map(str::to_string),
        project_id,
        cap_secs,
        total_agent_activity_secs,
        developer_active_secs,
        parallel_activity_secs,
        active_time_at_60s,
        active_time_at_120s,
        active_time_at_300s,
        sensitivity_warning,
        sensitivity_explanation,
        median_time_to_first_edit_secs: median_f64(&time_to_first_edit),
        median_recovery_after_error_secs: median_f64(&recovery_after_error),
        median_tools_before_first_edit: median_f64(&tools_before_first_edit),
        resumed_after_interruption_sessions: resumed_sessions,
        timestamp_coverage,
        sessions_in_scope,
        sessions_with_valid_timestamps: sessions_with_two_ts,
        by_project: project_rows,
        by_source: source_rows,
        notes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_conn() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        for sql in [
            include_str!("../migrations/001_initial.sql"),
            include_str!("../migrations/004_telemetry_integrity.sql"),
        ] {
            conn.execute_batch(sql).unwrap();
        }
        conn
    }

    fn insert_project(conn: &Connection, id: i64, name: &str) {
        conn.execute(
            "INSERT INTO projects (id, name, root_path, created_at, updated_at)
             VALUES (?1, ?2, ?3, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            params![id, name, format!("/tmp/{name}")],
        )
        .unwrap();
    }

    fn insert_session(
        conn: &Connection,
        id: &str,
        source: &str,
        project_id: Option<i64>,
        started_at: Option<&str>,
    ) {
        conn.execute(
            "INSERT INTO sessions (id, source_name, project_id, started_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![id, source, project_id, started_at],
        )
        .unwrap();
    }

    #[allow(clippy::too_many_arguments)]
    fn insert_event(
        conn: &Connection,
        session_id: &str,
        seq: i64,
        ts: Option<&str>,
        event_type: &str,
        tool_name: Option<&str>,
        is_error: i64,
    ) {
        conn.execute(
            "INSERT INTO events (session_id, seq, timestamp, role, event_type, content, tool_name, is_error)
             VALUES (?1, ?2, ?3, 'assistant', ?4, '', ?5, ?6)",
            params![session_id, seq, ts, event_type, tool_name, is_error],
        )
        .unwrap();
    }

    #[test]
    fn multi_day_idle_gap_is_capped_at_120s_by_default() {
        let conn = test_conn();
        insert_session(
            &conn,
            "s1",
            "claude_code",
            None,
            Some("2026-01-01T10:00:00Z"),
        );
        insert_event(
            &conn,
            "s1",
            1,
            Some("2026-01-01T10:00:00Z"),
            "message",
            None,
            0,
        );
        insert_event(
            &conn,
            "s1",
            2,
            Some("2026-01-01T10:00:30Z"),
            "message",
            None,
            0,
        );
        insert_event(
            &conn,
            "s1",
            3,
            Some("2026-01-03T10:00:30Z"),
            "message",
            None,
            0,
        );

        let response = compute_activity_metrics(&conn, None, None, None, None).unwrap();
        assert_eq!(response.cap_secs, 120);
        assert!((response.total_agent_activity_secs - 150.0).abs() < 1e-6);
        assert!((response.developer_active_secs - 150.0).abs() < 1e-6);
        assert!((response.parallel_activity_secs - 0.0).abs() < 1e-6);
        assert!((response.active_time_at_60s - 90.0).abs() < 1e-6);
        assert!((response.active_time_at_120s - 150.0).abs() < 1e-6);
        assert!((response.active_time_at_300s - 330.0).abs() < 1e-6);
        assert!(response.sensitivity_warning);
        assert!(response
            .sensitivity_explanation
            .as_deref()
            .unwrap_or("")
            .contains("sensitive"));
        assert!((response.timestamp_coverage - 1.0).abs() < 1e-6);

        let capped_60 = compute_activity_metrics(&conn, None, None, None, Some(60)).unwrap();
        assert_eq!(capped_60.cap_secs, 60);
        assert!((capped_60.total_agent_activity_secs - 90.0).abs() < 1e-6);
        assert!((capped_60.developer_active_secs - 90.0).abs() < 1e-6);

        let clamped = compute_activity_metrics(&conn, None, None, None, Some(1)).unwrap();
        assert_eq!(clamped.cap_secs, 30);
        assert!((clamped.total_agent_activity_secs - 60.0).abs() < 1e-6);
    }

    #[test]
    fn parallel_overlapping_sessions_are_merged_without_double_counting() {
        let conn = test_conn();
        insert_session(
            &conn,
            "a",
            "claude_code",
            None,
            Some("2026-01-01T10:00:00Z"),
        );
        insert_event(
            &conn,
            "a",
            1,
            Some("2026-01-01T10:00:00Z"),
            "message",
            None,
            0,
        );
        insert_event(
            &conn,
            "a",
            2,
            Some("2026-01-01T10:01:00Z"),
            "message",
            None,
            0,
        );

        insert_session(
            &conn,
            "b",
            "claude_code",
            None,
            Some("2026-01-01T10:00:30Z"),
        );
        insert_event(
            &conn,
            "b",
            1,
            Some("2026-01-01T10:00:30Z"),
            "message",
            None,
            0,
        );
        insert_event(
            &conn,
            "b",
            2,
            Some("2026-01-01T10:01:30Z"),
            "message",
            None,
            0,
        );

        let response = compute_activity_metrics(&conn, None, None, None, None).unwrap();
        assert!((response.total_agent_activity_secs - 120.0).abs() < 1e-6);
        assert!((response.developer_active_secs - 90.0).abs() < 1e-6);
        assert!((response.parallel_activity_secs - 30.0).abs() < 1e-6);
        assert!(!response.sensitivity_warning);
        assert!((response.timestamp_coverage - 1.0).abs() < 1e-6);
    }

    #[test]
    fn missing_and_unparseable_timestamps_are_excluded_from_activity_and_coverage() {
        let conn = test_conn();
        insert_session(&conn, "no-ts", "claude_code", None, None);
        insert_event(&conn, "no-ts", 1, None, "message", None, 0);
        insert_event(&conn, "no-ts", 2, Some(""), "message", None, 0);
        insert_event(
            &conn,
            "no-ts",
            3,
            Some("not-a-timestamp"),
            "message",
            None,
            0,
        );

        insert_session(&conn, "one-ts", "claude_code", None, None);
        insert_event(
            &conn,
            "one-ts",
            1,
            Some("2026-01-01T10:00:00Z"),
            "message",
            None,
            0,
        );
        insert_event(&conn, "one-ts", 2, None, "message", None, 0);

        insert_session(&conn, "good-ts", "claude_code", None, None);
        insert_event(
            &conn,
            "good-ts",
            1,
            Some("2026-01-01T10:00:00Z"),
            "message",
            None,
            0,
        );
        insert_event(
            &conn,
            "good-ts",
            2,
            Some("2026-01-01T10:00:10Z"),
            "message",
            None,
            0,
        );

        let response = compute_activity_metrics(&conn, None, None, None, None).unwrap();
        assert_eq!(response.sessions_in_scope, 3);
        assert_eq!(response.sessions_with_valid_timestamps, 1);
        assert!((response.total_agent_activity_secs - 10.0).abs() < 1e-6);
        assert!((response.timestamp_coverage - (1.0 / 3.0)).abs() < 1e-6);
    }

    #[test]
    fn negative_deltas_are_ignored() {
        let conn = test_conn();
        insert_session(&conn, "s1", "claude_code", None, None);
        insert_event(
            &conn,
            "s1",
            1,
            Some("2026-01-01T10:01:00Z"),
            "message",
            None,
            0,
        );
        insert_event(
            &conn,
            "s1",
            2,
            Some("2026-01-01T10:00:00Z"),
            "message",
            None,
            0,
        );
        insert_event(
            &conn,
            "s1",
            3,
            Some("2026-01-01T10:00:30Z"),
            "message",
            None,
            0,
        );

        let response = compute_activity_metrics(&conn, None, None, None, None).unwrap();
        assert!((response.total_agent_activity_secs - 0.0).abs() < 1e-6);
        assert!((response.developer_active_secs - 0.0).abs() < 1e-6);
        assert!((response.timestamp_coverage - 1.0).abs() < 1e-6);
    }

    #[test]
    fn intervals_are_clipped_to_requested_date_range() {
        let conn = test_conn();
        insert_session(
            &conn,
            "s1",
            "claude_code",
            None,
            Some("2026-01-02T00:00:00Z"),
        );
        insert_event(
            &conn,
            "s1",
            1,
            Some("2026-01-01T23:59:00Z"),
            "message",
            None,
            0,
        );
        insert_event(
            &conn,
            "s1",
            2,
            Some("2026-01-02T00:00:30Z"),
            "message",
            None,
            0,
        );

        let response =
            compute_activity_metrics(&conn, Some("2026-01-02"), Some("2026-01-02"), None, None)
                .unwrap();
        assert!((response.total_agent_activity_secs - 30.0).abs() < 1e-6);
        assert!((response.developer_active_secs - 30.0).abs() < 1e-6);
        assert!((response.timestamp_coverage - 1.0).abs() < 1e-6);
    }

    #[test]
    fn workflow_efficiency_metrics_and_breakdowns() {
        let conn = test_conn();
        insert_project(&conn, 1, "alpha");
        insert_project(&conn, 2, "alpha-worktree");
        conn.execute(
            "INSERT INTO project_identity (
                project_id, canonical_project_id, canonical_key, identity_reason,
                identity_confidence, updated_at
             ) VALUES (2, 1, 'alpha', 'worktree_parent', 1.0, '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();

        insert_session(
            &conn,
            "sess-a",
            "claude_code",
            Some(1),
            Some("2026-01-01T10:00:00Z"),
        );
        insert_event(
            &conn,
            "sess-a",
            1,
            Some("2026-01-01T10:00:00Z"),
            "message",
            None,
            0,
        );
        insert_event(
            &conn,
            "sess-a",
            2,
            Some("2026-01-01T10:00:10Z"),
            "tool_use",
            Some("Read"),
            0,
        );
        insert_event(
            &conn,
            "sess-a",
            3,
            Some("2026-01-01T10:00:20Z"),
            "tool_use",
            Some("Edit"),
            0,
        );

        insert_session(
            &conn,
            "sess-b",
            "claude_code",
            Some(2),
            Some("2026-01-01T10:00:00Z"),
        );
        insert_event(
            &conn,
            "sess-b",
            1,
            Some("2026-01-01T10:00:00Z"),
            "message",
            None,
            0,
        );
        insert_event(
            &conn,
            "sess-b",
            2,
            Some("2026-01-01T10:00:05Z"),
            "tool_use",
            Some("Read"),
            0,
        );
        insert_event(
            &conn,
            "sess-b",
            3,
            Some("2026-01-01T10:00:10Z"),
            "tool_result",
            None,
            1,
        );
        insert_event(
            &conn,
            "sess-b",
            4,
            Some("2026-01-01T10:00:15Z"),
            "tool_use",
            Some("Write"),
            0,
        );
        insert_event(
            &conn,
            "sess-b",
            5,
            Some("2026-01-01T10:00:25Z"),
            "tool_result",
            None,
            0,
        );

        let event_id: i64 = conn
            .query_row(
                "SELECT id FROM events WHERE session_id = 'sess-a' AND seq = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO event_metadata (
                event_id, session_id, interaction_intent, classification_version, updated_at
             ) VALUES (?1, 'sess-a', 'continuation_request', 'test', '2026-01-01T00:00:00Z')",
            params![event_id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO session_intervention_metrics (
                session_id, interruptions, classification_version, updated_at
             ) VALUES ('sess-b', 1, 'test', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();

        let response = compute_activity_metrics(&conn, None, None, None, None).unwrap();
        assert!((response.total_agent_activity_secs - 45.0).abs() < 1e-6);
        assert!((response.developer_active_secs - 25.0).abs() < 1e-6);
        assert!((response.parallel_activity_secs - 20.0).abs() < 1e-6);
        assert!((response.median_time_to_first_edit_secs - 17.5).abs() < 1e-6);
        assert!((response.median_tools_before_first_edit - 1.0).abs() < 1e-6);
        assert!((response.median_recovery_after_error_secs - 5.0).abs() < 1e-6);
        assert_eq!(response.resumed_after_interruption_sessions, 2);
        assert!((response.timestamp_coverage - 1.0).abs() < 1e-6);

        assert_eq!(response.by_project.len(), 1);
        let project = &response.by_project[0];
        assert_eq!(project.project_id, Some(1));
        assert_eq!(project.project_name, "alpha");
        assert_eq!(project.sessions, 2);
        assert!((project.agent_activity_secs - 45.0).abs() < 1e-6);

        assert_eq!(response.by_source.len(), 1);
        let source = &response.by_source[0];
        assert_eq!(source.source, "claude_code");
        assert_eq!(source.sessions, 2);
        assert!((source.agent_activity_secs - 45.0).abs() < 1e-6);

        assert!(response
            .notes
            .iter()
            .any(|note| note.to_lowercase().contains("not measured human labor")));
        assert!(response
            .notes
            .iter()
            .any(|note| note.contains("Time to next successful action")));
    }

    #[test]
    fn interruption_without_follow_up_activity_is_not_counted_as_resumed() {
        let conn = test_conn();
        insert_session(
            &conn,
            "ended-on-interrupt",
            "claude_code",
            None,
            Some("2026-01-01T10:00:00Z"),
        );
        insert_event(
            &conn,
            "ended-on-interrupt",
            1,
            Some("2026-01-01T10:00:00Z"),
            "message",
            None,
            0,
        );
        insert_event(
            &conn,
            "ended-on-interrupt",
            2,
            Some("2026-01-01T10:00:10Z"),
            "message",
            None,
            0,
        );
        let last_event_id: i64 = conn
            .query_row(
                "SELECT id FROM events WHERE session_id = 'ended-on-interrupt' AND seq = 2",
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO event_metadata (
                event_id, session_id, interaction_intent, classification_version, updated_at
             ) VALUES (?1, 'ended-on-interrupt', 'interruption', 'test', '2026-01-01T00:00:00Z')",
            params![last_event_id],
        )
        .unwrap();

        // Session-level metric marker with only one event has no follow-up.
        insert_session(
            &conn,
            "metric-single",
            "claude_code",
            None,
            Some("2026-01-01T10:00:00Z"),
        );
        insert_event(
            &conn,
            "metric-single",
            1,
            Some("2026-01-01T10:00:00Z"),
            "message",
            None,
            0,
        );
        conn.execute(
            "INSERT INTO session_intervention_metrics (
                session_id, interruptions, classification_version, updated_at
             ) VALUES ('metric-single', 1, 'test', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();

        // Control: marker followed by a later event is a real resumption.
        insert_session(
            &conn,
            "resumed",
            "claude_code",
            None,
            Some("2026-01-01T10:00:00Z"),
        );
        insert_event(
            &conn,
            "resumed",
            1,
            Some("2026-01-01T10:00:00Z"),
            "message",
            None,
            0,
        );
        insert_event(
            &conn,
            "resumed",
            2,
            Some("2026-01-01T10:00:10Z"),
            "message",
            None,
            0,
        );
        let marker_id: i64 = conn
            .query_row(
                "SELECT id FROM events WHERE session_id = 'resumed' AND seq = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute(
            "INSERT INTO event_metadata (
                event_id, session_id, interaction_intent, classification_version, updated_at
             ) VALUES (?1, 'resumed', 'interruption', 'test', '2026-01-01T00:00:00Z')",
            params![marker_id],
        )
        .unwrap();

        let response = compute_activity_metrics(&conn, None, None, None, None).unwrap();
        assert_eq!(response.resumed_after_interruption_sessions, 1);
    }

    #[test]
    fn date_scoped_query_clips_efficiency_events_to_window() {
        let conn = test_conn();
        insert_session(
            &conn,
            "clipped",
            "claude_code",
            None,
            Some("2026-12-01T10:00:00Z"),
        );
        // November events that must not leak into a December query.
        insert_event(
            &conn,
            "clipped",
            1,
            Some("2026-11-30T10:00:00Z"),
            "message",
            None,
            0,
        );
        insert_event(
            &conn,
            "clipped",
            2,
            Some("2026-11-30T10:00:05Z"),
            "tool_use",
            Some("Edit"),
            0,
        );
        insert_event(
            &conn,
            "clipped",
            3,
            Some("2026-11-30T10:00:06Z"),
            "tool_result",
            None,
            1,
        );
        insert_event(
            &conn,
            "clipped",
            4,
            Some("2026-11-30T10:00:16Z"),
            "tool_result",
            None,
            0,
        );
        // December events inside the requested window.
        insert_event(
            &conn,
            "clipped",
            5,
            Some("2026-12-01T10:00:00Z"),
            "message",
            None,
            0,
        );
        insert_event(
            &conn,
            "clipped",
            6,
            Some("2026-12-01T10:00:07Z"),
            "tool_use",
            Some("Edit"),
            0,
        );
        insert_event(
            &conn,
            "clipped",
            7,
            Some("2026-12-01T10:00:10Z"),
            "tool_result",
            None,
            1,
        );
        insert_event(
            &conn,
            "clipped",
            8,
            Some("2026-12-01T10:00:13Z"),
            "tool_result",
            None,
            0,
        );

        let december =
            compute_activity_metrics(&conn, Some("2026-12-01"), Some("2026-12-01"), None, None)
                .unwrap();
        assert!((december.median_time_to_first_edit_secs - 7.0).abs() < 1e-6);
        assert!((december.median_recovery_after_error_secs - 3.0).abs() < 1e-6);
        assert!((december.median_tools_before_first_edit - 0.0).abs() < 1e-6);

        let november =
            compute_activity_metrics(&conn, Some("2026-11-30"), Some("2026-11-30"), None, None)
                .unwrap();
        assert!((november.median_time_to_first_edit_secs - 5.0).abs() < 1e-6);
        assert!((november.median_recovery_after_error_secs - 10.0).abs() < 1e-6);
    }
}
