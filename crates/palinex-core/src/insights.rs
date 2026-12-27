use anyhow::Result;
use chrono::{Duration, NaiveDate, Utc};
use rusqlite::{named_params, params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeSet, HashMap, HashSet};

use crate::date_range::DateRange;
use crate::evolution::RETURNING_GAP_DAYS;

pub const ANALYSIS_VERSION: &str = "2";
const INSIGHTS_SCHEMA: &str = "insights_v2-all-tokens";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceRef {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seq: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl EvidenceRef {
    fn session(id: String, note: Option<String>) -> Self {
        Self {
            session_id: Some(id),
            project_id: None,
            source: None,
            model: None,
            seq: None,
            note,
        }
    }
    fn project(id: i64, note: Option<String>) -> Self {
        Self {
            session_id: None,
            project_id: Some(id),
            source: None,
            model: None,
            seq: None,
            note,
        }
    }
    fn source(name: String, note: Option<String>) -> Self {
        Self {
            session_id: None,
            project_id: None,
            source: Some(name),
            model: None,
            seq: None,
            note,
        }
    }
    #[allow(dead_code)] // symmetric constructor kept alongside session/source/model refs
    fn model(name: String, note: Option<String>) -> Self {
        Self {
            session_id: None,
            project_id: None,
            source: None,
            model: Some(name),
            seq: None,
            note,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InsightBreakdownRow {
    pub key: String,
    pub label: String,
    pub current: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub change_percent: Option<f64>,
    pub sample_size: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_sample_size: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InsightFinding {
    pub id: i64,
    pub insight_type: String,
    pub category: String,
    pub title: String,
    pub summary: String,
    /// observed | inferred | verified
    pub classification: String,
    /// all | project | source | project+source
    pub scope: String,
    pub is_global: bool,
    pub scope_project_id: Option<i64>,
    pub scope_source: Option<String>,
    pub project_id: Option<i64>,
    pub source: Option<String>,
    pub model: Option<String>,
    pub period_start: Option<String>,
    pub period_end: Option<String>,
    pub comparison_from: Option<String>,
    pub comparison_to: Option<String>,
    pub metric_value: Option<f64>,
    pub baseline_value: Option<f64>,
    pub sample_size: i64,
    pub eligible_population: i64,
    pub coverage: Option<f64>,
    pub evidence: Vec<EvidenceRef>,
    pub breakdown: Vec<InsightBreakdownRow>,
    pub limitations: Vec<String>,
    pub composition_effect: bool,
    pub confidence_rationale: String,
    pub suggested_action: String,
    pub verification_method: String,
    pub generated_at: String,
    pub analysis_version: String,
}

#[derive(Debug, Default, Clone, Deserialize)]
pub struct InsightFilter {
    pub category: Option<String>,
    pub project_id: Option<i64>,
    pub source: Option<String>,
}

#[derive(Clone)]
struct ScopeCtx {
    from: Option<String>,
    to: Option<String>,
    project_id: Option<i64>,
    source: Option<String>,
}

impl ScopeCtx {
    fn from_range_filter(range: &DateRange, filter: &InsightFilter) -> Self {
        let source = filter
            .source
            .as_deref()
            .map(|s| s.trim().to_lowercase())
            .filter(|s| !s.is_empty());
        Self {
            from: range.from.clone(),
            to: range.to.clone(),
            project_id: filter.project_id,
            source,
        }
    }
    fn with_range(&self, range: &DateRange) -> Self {
        Self {
            from: range.from.clone(),
            to: range.to.clone(),
            ..self.clone()
        }
    }
    fn with_source(&self, source: &str) -> Self {
        Self {
            source: Some(source.to_string()),
            ..self.clone()
        }
    }
    fn is_filtered(&self) -> bool {
        self.project_id.is_some() || self.source.is_some()
    }
    fn scope_name(&self) -> String {
        match (self.project_id.is_some(), self.source.is_some()) {
            (true, true) => "project+source",
            (true, false) => "project",
            (false, true) => "source",
            (false, false) => "all",
        }
        .to_string()
    }
}

struct DraftFinding {
    insight_type: &'static str,
    category: &'static str,
    title: String,
    summary: String,
    classification: &'static str,
    is_global: bool,
    project_id: Option<i64>,
    source: Option<String>,
    model: Option<String>,
    metric_value: Option<f64>,
    baseline_value: Option<f64>,
    sample_size: i64,
    eligible_population: i64,
    coverage: Option<f64>,
    evidence: Vec<EvidenceRef>,
    breakdown: Vec<InsightBreakdownRow>,
    limitations: Vec<String>,
    composition_effect: bool,
    confidence_rationale: String,
    suggested_action: String,
    verification_method: String,
}

fn parse_day(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(&s[..s.len().min(10)], "%Y-%m-%d").ok()
}

fn day_string(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

fn median(values: &[f64]) -> f64 {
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

fn percentile(values: &[f64], p: f64) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let idx = ((sorted.len() - 1) as f64 * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

fn effective_comparison_range(range: &DateRange, today: NaiveDate) -> (DateRange, DateRange) {
    if range.from.is_some() && range.to.is_some() {
        (range.clone(), range.previous_equivalent())
    } else {
        let current = DateRange {
            kind: "30d".to_string(),
            from: Some(day_string(today - Duration::days(29))),
            to: Some(day_string(today)),
        };
        let previous = current.previous_equivalent();
        (current, previous)
    }
}

fn project_scope_sql(alias: &str) -> String {
    format!(
        "(:project IS NULL OR {alias}.project_id = :project OR {alias}.project_id IN (SELECT project_id FROM project_identity WHERE canonical_project_id = :project))"
    )
}

fn session_scope_clause(alias: &str) -> String {
    format!(
        "{alias}.started_at IS NOT NULL AND {alias}.started_at != '' \
         AND (:from IS NULL OR substr({alias}.started_at,1,10) >= :from) \
         AND (:to IS NULL OR substr({alias}.started_at,1,10) <= :to) \
         AND {project_clause} \
         AND (:source IS NULL OR {alias}.source_name = :source)",
        project_clause = project_scope_sql(alias)
    )
}

fn usage_scope_clause(mu_alias: &str, s_alias: &str) -> String {
    format!(
        "{mu_alias}.day >= '2020-01-01' AND {mu_alias}.model != '<synthetic>' \
         AND (:from IS NULL OR {mu_alias}.day >= :from) \
         AND (:to IS NULL OR {mu_alias}.day <= :to) \
         AND {project_clause} \
         AND (:source IS NULL OR {s_alias}.source_name = :source)",
        project_clause = project_scope_sql(s_alias)
    )
}

fn event_scope_clause(e_alias: &str, s_alias: &str) -> String {
    format!(
        "(:from IS NULL OR substr(COALESCE({e_alias}.timestamp, {s_alias}.started_at),1,10) >= :from) \
         AND (:to IS NULL OR substr(COALESCE({e_alias}.timestamp, {s_alias}.started_at),1,10) <= :to) \
         AND {project_clause} \
         AND (:source IS NULL OR {s_alias}.source_name = :source)",
        project_clause = project_scope_sql(s_alias)
    )
}

fn tool_scope_clause(tc_alias: &str, s_alias: &str) -> String {
    format!(
        "(:from IS NULL OR substr(COALESCE({tc_alias}.timestamp, {s_alias}.started_at),1,10) >= :from) \
         AND (:to IS NULL OR substr(COALESCE({tc_alias}.timestamp, {s_alias}.started_at),1,10) <= :to) \
         AND {project_clause} \
         AND (:source IS NULL OR {s_alias}.source_name = :source)",
        project_clause = project_scope_sql(s_alias)
    )
}

fn period_session_stats(conn: &Connection, ctx: &ScopeCtx) -> Result<(i64, i64, i64, i64, i64)> {
    let clause = session_scope_clause("s");
    let sql = format!(
        "SELECT COUNT(*), COALESCE(SUM(s.tool_call_count),0), COALESCE(SUM(s.correction_signals),0),
                COALESCE(SUM(s.error_signals),0), COUNT(DISTINCT substr(s.started_at,1,10))
         FROM sessions s WHERE {clause}"
    );
    let row = conn.query_row(
        &sql,
        named_params! {
            ":from": ctx.from.as_deref(),
            ":to": ctx.to.as_deref(),
            ":project": ctx.project_id,
            ":source": ctx.source.as_deref(),
        },
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
    )?;
    Ok(row)
}

#[derive(Default, Clone, Copy)]
#[allow(dead_code)] // aggregate columns kept for completeness; only some are reported today
struct UsageStats {
    input_output: i64,
    cache_read: i64,
    cache_write: i64,
    cost: f64,
}

fn period_usage_stats(conn: &Connection, ctx: &ScopeCtx) -> Result<UsageStats> {
    let clause = usage_scope_clause("mu", "s");
    let sql = format!(
        "SELECT COALESCE(SUM(mu.input_tokens + mu.output_tokens + mu.cache_read_tokens + mu.cache_write_tokens),0),
                COALESCE(SUM(mu.cache_read_tokens),0),
                COALESCE(SUM(mu.cache_write_tokens),0),
                COALESCE(SUM(mu.estimated_cost_usd),0.0)
         FROM model_usage mu JOIN sessions s ON s.id = mu.session_id
         WHERE {clause}"
    );
    let row = conn.query_row(
        &sql,
        named_params! {
            ":from": ctx.from.as_deref(),
            ":to": ctx.to.as_deref(),
            ":project": ctx.project_id,
            ":source": ctx.source.as_deref(),
        },
        |r| {
            Ok(UsageStats {
                input_output: r.get(0)?,
                cache_read: r.get(1)?,
                cache_write: r.get(2)?,
                cost: r.get(3)?,
            })
        },
    )?;
    Ok(row)
}

fn period_tool_error_stats(conn: &Connection, ctx: &ScopeCtx) -> Result<(i64, i64)> {
    let clause = tool_scope_clause("tc", "s");
    let sql = format!(
        "SELECT COUNT(*), COALESCE(SUM(tc.is_error),0)
         FROM tool_calls tc LEFT JOIN sessions s ON s.id = tc.session_id
         WHERE {clause}"
    );
    let row = conn.query_row(
        &sql,
        named_params! {
            ":from": ctx.from.as_deref(),
            ":to": ctx.to.as_deref(),
            ":project": ctx.project_id,
            ":source": ctx.source.as_deref(),
        },
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(row)
}

fn period_multi_model(conn: &Connection, ctx: &ScopeCtx) -> Result<(i64, i64)> {
    let (sessions, _, _, _, _) = period_session_stats(conn, ctx)?;
    let clause = session_scope_clause("s");
    let sql = format!(
        "SELECT COUNT(*) FROM sessions s
         WHERE {clause}
           AND (SELECT COUNT(DISTINCT mu.model) FROM model_usage mu
                WHERE mu.session_id = s.id AND mu.model != '<synthetic>' AND mu.day >= '2020-01-01'
                  AND (:from IS NULL OR mu.day >= :from)
                  AND (:to IS NULL OR mu.day <= :to)) > 1"
    );
    let multi: i64 = conn.query_row(
        &sql,
        named_params! {
            ":from": ctx.from.as_deref(),
            ":to": ctx.to.as_deref(),
            ":project": ctx.project_id,
            ":source": ctx.source.as_deref(),
        },
        |r| r.get(0),
    )?;
    Ok((sessions, multi))
}

fn sources_in_scope(conn: &Connection, ctx: &ScopeCtx) -> Result<Vec<String>> {
    let sql = format!(
        "SELECT DISTINCT s.source_name FROM sessions s
         WHERE s.started_at IS NOT NULL AND s.started_at != ''
           AND {project_clause}
           AND (:source IS NULL OR s.source_name = :source)
         ORDER BY s.source_name",
        project_clause = project_scope_sql("s"),
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            named_params! {
                ":project": ctx.project_id,
                ":source": ctx.source.as_deref(),
            },
            |r| r.get::<_, String>(0),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn source_timestamp_coverage(conn: &Connection, ctx: &ScopeCtx, source: &str) -> Result<f64> {
    let sql = format!(
        "SELECT COUNT(*), COALESCE(SUM(CASE WHEN s.started_at IS NOT NULL AND s.started_at != '' THEN 1 ELSE 0 END),0)
         FROM sessions s
         WHERE s.source_name = :source
           AND {project_clause}",
        project_clause = project_scope_sql("s"),
    );
    let (total, with_ts): (i64, i64) = conn.query_row(
        &sql,
        named_params! { ":source": source, ":project": ctx.project_id },
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(if total > 0 {
        (with_ts as f64 / total as f64).clamp(0.0, 1.0)
    } else {
        1.0
    })
}

fn source_token_coverage(conn: &Connection, ctx: &ScopeCtx, source: &str) -> Result<(i64, f64)> {
    let src_ctx = ctx.with_source(source);
    let (sessions, _, _, _, _) = period_session_stats(conn, &src_ctx)?;
    if sessions == 0 {
        return Ok((0, 1.0));
    }
    let session_clause = session_scope_clause("s");
    let clause = usage_scope_clause("mu", "s");
    let sql = format!(
        "SELECT COUNT(DISTINCT s.id)
         FROM sessions s JOIN model_usage mu ON mu.session_id = s.id
         WHERE {session_clause} AND {clause} AND s.source_name = :source
           AND (mu.input_tokens + mu.output_tokens + mu.cache_read_tokens + mu.cache_write_tokens) > 0"
    );
    let with_tokens: i64 = conn.query_row(
        &sql,
        named_params! {
            ":from": ctx.from.as_deref(),
            ":to": ctx.to.as_deref(),
            ":project": ctx.project_id,
            ":source": source,
        },
        |r| r.get(0),
    )?;
    Ok((
        sessions,
        (with_tokens as f64 / sessions as f64).clamp(0.0, 1.0),
    ))
}

fn source_tool_result_coverage(conn: &Connection, ctx: &ScopeCtx, source: &str) -> Result<f64> {
    let clause = event_scope_clause("e", "s");
    let sql = format!(
        "SELECT COALESCE(SUM(CASE WHEN e.event_type = 'tool_use' THEN 1 ELSE 0 END),0),
                COALESCE(SUM(CASE WHEN e.event_type = 'tool_result' THEN 1 ELSE 0 END),0)
         FROM events e JOIN sessions s ON s.id = e.session_id
         WHERE e.event_type IN ('tool_use','tool_result') AND s.source_name = :source AND {clause}"
    );
    let (uses, results): (i64, i64) = conn.query_row(
        &sql,
        named_params! {
            ":from": ctx.from.as_deref(),
            ":to": ctx.to.as_deref(),
            ":project": ctx.project_id,
            ":source": source,
        },
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    if uses > 0 {
        Ok((results as f64 / uses as f64).clamp(0.0, 1.0))
    } else {
        let src_ctx = ctx.with_source(source);
        let (calls, _) = period_tool_error_stats(conn, &src_ctx)?;
        Ok(if calls > 0 { 0.0 } else { 1.0 })
    }
}

fn coverage_rows(conn: &Connection, ctx: &ScopeCtx, kind: &str) -> Result<Vec<(String, i64, f64)>> {
    let sources = sources_in_scope(conn, ctx)?;
    let mut rows = Vec::new();
    for source in sources {
        let (sample, coverage) = match kind {
            "timestamp" => {
                let (sessions, _, _, _, _) = period_session_stats(conn, &ctx.with_source(&source))?;
                (sessions, source_timestamp_coverage(conn, ctx, &source)?)
            }
            "token" => {
                let (sessions, cov) = source_token_coverage(conn, ctx, &source)?;
                (sessions, cov)
            }
            _ => {
                let (sessions, _, _, _, _) = period_session_stats(conn, &ctx.with_source(&source))?;
                (sessions, source_tool_result_coverage(conn, ctx, &source)?)
            }
        };
        if sample > 0 {
            rows.push((source, sample, coverage.clamp(0.0, 1.0)));
        }
    }
    Ok(rows)
}

#[allow(clippy::type_complexity)]
fn coverage_comparable(
    conn: &Connection,
    ctx: &ScopeCtx,
    kind: &str,
    threshold: f64,
) -> Result<(bool, Vec<(String, i64, f64)>)> {
    let rows = coverage_rows(conn, ctx, kind)?;
    if rows.len() <= 1 {
        return Ok((true, rows));
    }
    let min = rows.iter().map(|r| r.2).fold(f64::INFINITY, f64::min);
    let max = rows.iter().map(|r| r.2).fold(f64::NEG_INFINITY, f64::max);
    Ok((min >= threshold && (max - min) <= 0.25, rows))
}

fn coverage_limitations(rows: &[(String, i64, f64)]) -> Vec<String> {
    rows.iter()
        .map(|(source, sessions, cov)| {
            format!(
                "{} telemetry coverage: {:.0}% across {} sessions in scope.",
                crate::discovery::display_name_for(source),
                cov * 100.0,
                sessions
            )
        })
        .collect()
}

fn detect_composition_effect(
    aggregate_change_percent: f64,
    strata: &[(String, f64, i64)],
) -> (bool, Vec<String>) {
    let mut notes = Vec::new();
    if strata.is_empty() || aggregate_change_percent.abs() < 1.0 {
        return (false, notes);
    }
    let total_weight: i64 = strata.iter().map(|s| s.2).sum();
    if total_weight <= 0 {
        return (false, notes);
    }
    let agg_dir = aggregate_change_percent.signum();
    let mut largest: Option<&(String, f64, i64)> = None;
    let mut opposite = false;
    for s in strata {
        if s.2 <= 0 {
            continue;
        }
        if largest.map(|l| s.2 > l.2).unwrap_or(true) {
            largest = Some(s);
        }
        let share = s.2 as f64 / total_weight as f64;
        if share >= 0.10 && s.1.abs() >= 5.0 && s.1.signum() != agg_dir {
            opposite = true;
        }
    }
    if let Some(l) = largest {
        if l.1.abs() >= 5.0 && l.1.signum() != agg_dir {
            opposite = true;
            notes.push(format!(
                "Possible composition effect: aggregate change is {:.1}% while the largest source stratum ({}) changed {:.1}%.",
                aggregate_change_percent,
                crate::discovery::display_name_for(&l.0),
                l.1
            ));
        }
    }
    (opposite, notes)
}

fn scope_finding(ctx: &ScopeCtx, is_global: bool) -> (String, bool, Option<i64>, Option<String>) {
    (
        ctx.scope_name(),
        is_global,
        ctx.project_id,
        ctx.source.clone(),
    )
}

fn make_finding(
    id: i64,
    d: &DraftFinding,
    ctx: &ScopeCtx,
    range: &DateRange,
    comparison: Option<(&DateRange, &DateRange)>,
    generated_at: &str,
) -> InsightFinding {
    let (scope, is_global, scope_project_id, scope_source) = scope_finding(ctx, d.is_global);
    let (period_start, period_end, comparison_from, comparison_to) =
        if let Some((cur, prev)) = comparison {
            (
                cur.from.clone(),
                cur.to.clone(),
                Some(prev.from.clone().unwrap_or_default()).filter(|s| !s.is_empty()),
                Some(prev.to.clone().unwrap_or_default()).filter(|s| !s.is_empty()),
            )
        } else {
            (range.from.clone(), range.to.clone(), None, None)
        };
    let mut finding = InsightFinding {
        id,
        insight_type: d.insight_type.to_string(),
        category: d.category.to_string(),
        title: d.title.clone(),
        summary: d.summary.clone(),
        classification: d.classification.to_string(),
        scope,
        is_global,
        scope_project_id,
        scope_source,
        project_id: d.project_id,
        source: d.source.clone(),
        model: d.model.clone(),
        period_start,
        period_end,
        comparison_from,
        comparison_to,
        metric_value: d.metric_value,
        baseline_value: d.baseline_value,
        sample_size: d.sample_size,
        eligible_population: d.eligible_population,
        coverage: d.coverage.map(|c| c.clamp(0.0, 1.0)),
        evidence: d.evidence.clone(),
        breakdown: d.breakdown.clone(),
        limitations: d.limitations.clone(),
        composition_effect: d.composition_effect,
        confidence_rationale: d.confidence_rationale.clone(),
        suggested_action: d.suggested_action.clone(),
        verification_method: d.verification_method.clone(),
        generated_at: generated_at.to_string(),
        analysis_version: ANALYSIS_VERSION.to_string(),
    };
    for row in &mut finding.breakdown {
        row.coverage = row.coverage.map(|c| c.clamp(0.0, 1.0));
    }
    finding
}

// ---------------------------------------------------------------------------
// Cache
// ---------------------------------------------------------------------------

fn ensure_cache_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS insight_cache_entries (
            cache_key TEXT PRIMARY KEY,
            logical_scope TEXT NOT NULL,
            analysis_version TEXT NOT NULL,
            fingerprint TEXT NOT NULL,
            generated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_insight_cache_scope ON insight_cache_entries(logical_scope);
        CREATE TABLE IF NOT EXISTS insight_finding_payloads (
            finding_id INTEGER PRIMARY KEY,
            payload_json TEXT NOT NULL
        );",
    )?;
    Ok(())
}

fn hex_digest(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for b in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{:02x}", b);
    }
    out
}

pub(crate) fn data_fingerprint(conn: &Connection) -> Result<String> {
    let mut sql = String::from(
        "SELECT
            (SELECT COUNT(*) FROM sessions),
            (SELECT COALESCE(SUM(COALESCE(project_id,0)),0) FROM sessions),
            (SELECT COALESCE(SUM(COALESCE(tool_call_count,0)),0) FROM sessions),
            (SELECT COALESCE(SUM(COALESCE(correction_signals,0)),0) FROM sessions),
            (SELECT COALESCE(SUM(COALESCE(error_signals,0)),0) FROM sessions),
            (SELECT COALESCE(MAX(started_at),'') FROM sessions),
            (SELECT COUNT(*) FROM events),
            (SELECT COALESCE(MAX(id),0) FROM events),
            (SELECT COUNT(*) FROM tool_calls),
            (SELECT COALESCE(SUM(is_error),0) FROM tool_calls),
            (SELECT COUNT(*) FROM model_usage),
            (SELECT COALESCE(SUM(input_tokens + output_tokens + cache_read_tokens + cache_write_tokens),0) FROM model_usage),
            (SELECT COALESCE(ROUND(SUM(estimated_cost_usd),6),0.0) FROM model_usage),
            (SELECT COUNT(*) FROM projects)",
    );
    if crate::adapters::table_exists(conn, "settings")? {
        sql.push_str(", (SELECT value FROM settings WHERE key = 'data_revision')");
    }
    for table in [
        "event_metadata",
        "session_intervention_metrics",
        "project_identity",
        "tasks",
        "semantic_findings",
    ] {
        if crate::adapters::table_exists(conn, table)? {
            sql.push_str(&format!(", (SELECT COUNT(*) FROM {table})"));
        }
    }
    let row: Vec<String> = {
        let mut stmt = conn.prepare(&sql)?;
        stmt.query_row([], |r| {
            let mut out = Vec::new();
            for i in 0..r.as_ref().column_count() {
                let value: rusqlite::types::Value = r.get(i)?;
                out.push(format!("{value:?}"));
            }
            Ok(out)
        })?
    };
    Ok(hex_digest(&row.join("|")))
}

fn logical_scope_key(range: &DateRange, filter: &InsightFilter) -> String {
    let source = filter
        .source
        .as_deref()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "all".to_string());
    format!(
        "{}|from={}|to={}|project={}|source={}",
        INSIGHTS_SCHEMA,
        range.from.as_deref().unwrap_or("all"),
        range.to.as_deref().unwrap_or("all"),
        filter
            .project_id
            .map(|v| v.to_string())
            .unwrap_or_else(|| "all".to_string()),
        source
    )
}

pub fn invalidate_cache(conn: &Connection) -> Result<()> {
    ensure_cache_tables(conn)?;
    conn.execute_batch(
        "DELETE FROM insight_finding_payloads;
         DELETE FROM insight_cache_entries;
         DELETE FROM insight_findings;",
    )?;
    let _ = crate::adapters::data_changed(conn);
    Ok(())
}

fn load_cached_findings(conn: &Connection, cache_key: &str) -> Result<Option<Vec<InsightFinding>>> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM insight_cache_entries WHERE cache_key = ?1",
            params![cache_key],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Ok(None);
    }
    let mut stmt = conn.prepare(
        "SELECT f.id, p.payload_json
         FROM insight_findings f
         JOIN insight_finding_payloads p ON p.finding_id = f.id
         WHERE f.scope_key = ?1
         ORDER BY f.id ASC",
    )?;
    let rows = stmt
        .query_map(params![cache_key], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = Vec::new();
    for (id, payload) in rows {
        if let Ok(mut finding) = serde_json::from_str::<InsightFinding>(&payload) {
            finding.id = id;
            out.push(finding);
        }
    }
    Ok(Some(out))
}

fn persist_scope_findings(
    conn: &Connection,
    logical_scope: &str,
    cache_key: &str,
    fingerprint: &str,
    findings: &[InsightFinding],
    generated_at: &str,
) -> Result<()> {
    let old_keys: Vec<String> = {
        let mut stmt =
            conn.prepare("SELECT cache_key FROM insight_cache_entries WHERE logical_scope = ?1")?;
        let out = stmt
            .query_map(params![logical_scope], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        out
    };
    for old in &old_keys {
        let ids: Vec<i64> = {
            let mut stmt = conn.prepare("SELECT id FROM insight_findings WHERE scope_key = ?1")?;
            let out = stmt
                .query_map(params![old], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            out
        };
        for id in ids {
            conn.execute(
                "DELETE FROM insight_finding_payloads WHERE finding_id = ?1",
                params![id],
            )?;
        }
        conn.execute(
            "DELETE FROM insight_findings WHERE scope_key = ?1",
            params![old],
        )?;
    }
    conn.execute(
        "DELETE FROM insight_cache_entries WHERE logical_scope = ?1",
        params![logical_scope],
    )?;
    let ids: Vec<i64> = {
        let mut stmt = conn.prepare("SELECT id FROM insight_findings WHERE scope_key = ?1")?;
        let out = stmt
            .query_map(params![cache_key], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        out
    };
    for id in ids {
        conn.execute(
            "DELETE FROM insight_finding_payloads WHERE finding_id = ?1",
            params![id],
        )?;
    }
    conn.execute(
        "DELETE FROM insight_findings WHERE scope_key = ?1",
        params![cache_key],
    )?;
    for f in findings {
        let evidence_json = serde_json::to_string(&f.evidence).unwrap_or_else(|_| "[]".to_string());
        conn.execute(
            "INSERT INTO insight_findings (
                scope_key, insight_type, category, title, summary, classification,
                project_id, source, model, period_start, period_end, metric_value,
                baseline_value, sample_size, eligible_population, coverage,
                evidence_json, confidence_rationale, suggested_action,
                verification_method, generated_at, analysis_version
             ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)",
            params![
                cache_key,
                f.insight_type,
                f.category,
                f.title,
                f.summary,
                f.classification,
                f.project_id,
                f.source,
                f.model,
                f.period_start,
                f.period_end,
                f.metric_value,
                f.baseline_value,
                f.sample_size,
                f.eligible_population,
                f.coverage,
                evidence_json,
                f.confidence_rationale,
                f.suggested_action,
                f.verification_method,
                generated_at,
                ANALYSIS_VERSION
            ],
        )?;
        let id = conn.last_insert_rowid();
        let mut mut_copy = f.clone();
        mut_copy.id = id;
        let payload = serde_json::to_string(&mut_copy)?;
        conn.execute(
            "INSERT INTO insight_finding_payloads (finding_id, payload_json) VALUES (?1, ?2)",
            params![id, payload],
        )?;
    }
    conn.execute(
        "INSERT INTO insight_cache_entries (cache_key, logical_scope, analysis_version, fingerprint, generated_at)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![cache_key, logical_scope, ANALYSIS_VERSION, fingerprint, generated_at],
    )?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Scoped helpers
// ---------------------------------------------------------------------------

fn session_ids_for_project_scoped(
    conn: &Connection,
    project_id: i64,
    ctx: &ScopeCtx,
    limit: i64,
) -> Result<Vec<EvidenceRef>> {
    let clause = session_scope_clause("s");
    let sql = format!(
        "SELECT s.id FROM sessions s WHERE {clause}
           AND (s.project_id = :pid OR s.project_id IN (SELECT project_id FROM project_identity WHERE canonical_project_id = :pid))
         ORDER BY s.started_at DESC LIMIT :limit"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            named_params! {
                ":from": ctx.from.as_deref(),
                ":to": ctx.to.as_deref(),
                ":project": ctx.project_id,
                ":source": ctx.source.as_deref(),
                ":pid": project_id,
                ":limit": limit,
            },
            |r| Ok(EvidenceRef::session(r.get(0)?, None)),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn session_ids_for_model_scoped(
    conn: &Connection,
    model: &str,
    ctx: &ScopeCtx,
    limit: i64,
) -> Result<Vec<EvidenceRef>> {
    let clause = session_scope_clause("s");
    let sql = format!(
        "SELECT DISTINCT s.id FROM sessions s
         JOIN model_usage mu ON mu.session_id = s.id
         WHERE {clause} AND mu.model = :model
           AND mu.day >= '2020-01-01'
           AND (:from IS NULL OR mu.day >= :from) AND (:to IS NULL OR mu.day <= :to)
         ORDER BY s.started_at DESC LIMIT :limit"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            named_params! {
                ":from": ctx.from.as_deref(),
                ":to": ctx.to.as_deref(),
                ":project": ctx.project_id,
                ":source": ctx.source.as_deref(),
                ":model": model,
                ":limit": limit,
            },
            |r| Ok(EvidenceRef::session(r.get(0)?, None)),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn recent_session_ids_scoped(
    conn: &Connection,
    ctx: &ScopeCtx,
    limit: i64,
) -> Result<Vec<EvidenceRef>> {
    let clause = session_scope_clause("s");
    let sql = format!(
        "SELECT s.id FROM sessions s WHERE {clause} ORDER BY s.started_at DESC LIMIT :limit"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            named_params! {
                ":from": ctx.from.as_deref(),
                ":to": ctx.to.as_deref(),
                ":project": ctx.project_id,
                ":source": ctx.source.as_deref(),
                ":limit": limit,
            },
            |r| Ok(EvidenceRef::session(r.get(0)?, None)),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn error_session_ids_for_tool_scoped(
    conn: &Connection,
    tool_name: &str,
    ctx: &ScopeCtx,
    limit: i64,
) -> Result<Vec<EvidenceRef>> {
    let clause = tool_scope_clause("tc", "s");
    let sql = format!(
        "SELECT DISTINCT tc.session_id FROM tool_calls tc
         LEFT JOIN sessions s ON s.id = tc.session_id
         WHERE tc.tool_name = :tool AND tc.is_error = 1 AND {clause}
         ORDER BY tc.session_id LIMIT :limit"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            named_params! {
                ":tool": tool_name,
                ":from": ctx.from.as_deref(),
                ":to": ctx.to.as_deref(),
                ":project": ctx.project_id,
                ":source": ctx.source.as_deref(),
                ":limit": limit,
            },
            |r| Ok(EvidenceRef::session(r.get(0)?, None)),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn error_session_ids_scoped(
    conn: &Connection,
    ctx: &ScopeCtx,
    limit: i64,
) -> Result<Vec<EvidenceRef>> {
    let clause = tool_scope_clause("tc", "s");
    let sql = format!(
        "SELECT DISTINCT tc.session_id FROM tool_calls tc
         LEFT JOIN sessions s ON s.id = tc.session_id
         WHERE tc.is_error = 1 AND {clause}
         ORDER BY tc.session_id LIMIT :limit"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            named_params! {
                ":from": ctx.from.as_deref(),
                ":to": ctx.to.as_deref(),
                ":project": ctx.project_id,
                ":source": ctx.source.as_deref(),
                ":limit": limit,
            },
            |r| Ok(EvidenceRef::session(r.get(0)?, None)),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn multi_model_session_ids_scoped(
    conn: &Connection,
    ctx: &ScopeCtx,
    limit: i64,
) -> Result<Vec<EvidenceRef>> {
    let clause = session_scope_clause("s");
    let sql = format!(
        "SELECT s.id FROM sessions s WHERE {clause}
           AND (SELECT COUNT(DISTINCT mu.model) FROM model_usage mu
                WHERE mu.session_id = s.id AND mu.model != '<synthetic>' AND mu.day >= '2020-01-01'
                  AND (:from IS NULL OR mu.day >= :from) AND (:to IS NULL OR mu.day <= :to)) > 1
         ORDER BY s.started_at DESC LIMIT :limit"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            named_params! {
                ":from": ctx.from.as_deref(),
                ":to": ctx.to.as_deref(),
                ":project": ctx.project_id,
                ":source": ctx.source.as_deref(),
                ":limit": limit,
            },
            |r| Ok(EvidenceRef::session(r.get(0)?, None)),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn source_session_counts_scoped(conn: &Connection, ctx: &ScopeCtx) -> Result<HashMap<String, i64>> {
    let clause = session_scope_clause("s");
    let sql = format!(
        "SELECT s.source_name, COUNT(*) FROM sessions s WHERE {clause} GROUP BY s.source_name"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            named_params! {
                ":from": ctx.from.as_deref(),
                ":to": ctx.to.as_deref(),
                ":project": ctx.project_id,
                ":source": ctx.source.as_deref(),
            },
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
        )?
        .collect::<rusqlite::Result<HashMap<_, _>>>()?;
    Ok(rows)
}

fn load_project_dates_scoped(
    conn: &Connection,
    ctx: &ScopeCtx,
) -> Result<HashMap<i64, BTreeSet<String>>> {
    let clause = session_scope_clause("s");
    let sql = format!(
        "SELECT s.project_id, substr(s.started_at,1,10) FROM sessions s
         WHERE s.project_id IS NOT NULL AND {clause}"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut rows = stmt.query(named_params! {
        ":from": ctx.from.as_deref(),
        ":to": ctx.to.as_deref(),
        ":project": ctx.project_id,
        ":source": ctx.source.as_deref(),
    })?;
    let mut map: HashMap<i64, BTreeSet<String>> = HashMap::new();
    while let Some(r) = rows.next()? {
        map.entry(r.get(0)?).or_default().insert(r.get(1)?);
    }
    Ok(map)
}

fn project_name(conn: &Connection, project_id: i64) -> Result<String> {
    let name: Option<String> = conn
        .query_row(
            "SELECT name FROM projects WHERE id = ?1",
            params![project_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(name.unwrap_or_else(|| format!("Project #{project_id}")))
}

// ---------------------------------------------------------------------------
// Generator
// ---------------------------------------------------------------------------

fn compute_drafts(
    conn: &Connection,
    range: &DateRange,
    filter: &InsightFilter,
    today: NaiveDate,
) -> Result<Vec<DraftFinding>> {
    let ctx = ScopeCtx::from_range_filter(range, filter);
    let mut drafts: Vec<DraftFinding> = Vec::new();
    let min_period_sessions: i64 = if ctx.is_filtered() { 8 } else { 20 };

    // 1 & 2. Token and estimated-cost concentration.
    {
        let (total_scoped_sessions, _, _, _, _) = period_session_stats(conn, &ctx)?;
        #[derive(Clone)]
        struct GroupRow {
            key: String,
            label: String,
            project_id: Option<i64>,
            model: Option<String>,
            tokens: i64,
            cost: f64,
            sessions: i64,
        }
        let mut groups: Vec<GroupRow> = Vec::new();
        let grouped_by_project = ctx.project_id.is_none();
        if grouped_by_project {
            let sql = "SELECT s.project_id, p.name,
                    COALESCE(SUM(mu.input_tokens + mu.output_tokens + mu.cache_read_tokens + mu.cache_write_tokens), 0) AS tokens,
                    COALESCE(SUM(mu.estimated_cost_usd), 0.0) AS cost,
                    COUNT(DISTINCT s.id) AS sessions
                 FROM model_usage mu
                 JOIN sessions s ON s.id = mu.session_id
                 JOIN projects p ON p.id = s.project_id
                 WHERE s.project_id IS NOT NULL AND mu.day >= '2020-01-01' AND mu.model != '<synthetic>'
                   AND (:from IS NULL OR mu.day >= :from)
                   AND (:to IS NULL OR mu.day <= :to)
                   AND (:source IS NULL OR s.source_name = :source)
                 GROUP BY s.project_id, p.name
                 ORDER BY tokens DESC";
            let mut stmt = conn.prepare(sql)?;
            let mut rows = stmt.query(named_params! {
                ":from": ctx.from.as_deref(),
                ":to": ctx.to.as_deref(),
                ":source": ctx.source.as_deref(),
            })?;
            while let Some(r) = rows.next()? {
                let pid: i64 = r.get(0)?;
                groups.push(GroupRow {
                    key: format!("p:{pid}"),
                    label: r.get(1)?,
                    project_id: Some(pid),
                    model: None,
                    tokens: r.get(2)?,
                    cost: r.get(3)?,
                    sessions: r.get(4)?,
                });
            }
        } else {
            let sql = format!(
                "SELECT mu.model,
                    COALESCE(SUM(mu.input_tokens + mu.output_tokens + mu.cache_read_tokens + mu.cache_write_tokens), 0) AS tokens,
                    COALESCE(SUM(mu.estimated_cost_usd), 0.0) AS cost,
                    COUNT(DISTINCT s.id) AS sessions
                 FROM model_usage mu
                 JOIN sessions s ON s.id = mu.session_id
                 WHERE ({project_clause}) AND mu.day >= '2020-01-01' AND mu.model != '<synthetic>'
                   AND (:from IS NULL OR mu.day >= :from)
                   AND (:to IS NULL OR mu.day <= :to)
                   AND (:source IS NULL OR s.source_name = :source)
                 GROUP BY mu.model
                 ORDER BY tokens DESC",
                project_clause = project_scope_sql("s")
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(named_params! {
                ":project": ctx.project_id,
                ":from": ctx.from.as_deref(),
                ":to": ctx.to.as_deref(),
                ":source": ctx.source.as_deref(),
            })?;
            while let Some(r) = rows.next()? {
                let model: String = r.get(0)?;
                groups.push(GroupRow {
                    key: format!("m:{model}"),
                    label: model.clone(),
                    project_id: ctx.project_id,
                    model: Some(model),
                    tokens: r.get(1)?,
                    cost: r.get(2)?,
                    sessions: r.get(3)?,
                });
            }
        }
        let usage_sessions: i64 = {
            let sql = format!(
                "SELECT COUNT(DISTINCT s.id) FROM sessions s
                 JOIN model_usage mu ON mu.session_id = s.id
                 WHERE {} AND {}",
                session_scope_clause("s"),
                usage_scope_clause("mu", "s")
            );
            conn.query_row(
                &sql,
                named_params! {
                    ":from": ctx.from.as_deref(),
                    ":to": ctx.to.as_deref(),
                    ":project": ctx.project_id,
                    ":source": ctx.source.as_deref(),
                },
                |r| r.get(0),
            )?
        };
        let min_groups = if ctx.is_filtered() { 2 } else { 3 };
        let min_sessions = if ctx.is_filtered() { 5 } else { 10 };
        if groups.len() >= min_groups && usage_sessions >= min_sessions {
            let total_tokens: i64 = groups.iter().map(|g| g.tokens).sum();
            let total_cost: f64 = groups.iter().map(|g| g.cost).sum();
            let coverage = if total_scoped_sessions > 0 {
                Some((usage_sessions as f64 / total_scoped_sessions as f64).clamp(0.0, 1.0))
            } else {
                None
            };
            let group_kind = if grouped_by_project {
                "project"
            } else {
                "model"
            };
            let mut base_limitations = vec![
                "Estimated cost uses static API-equivalent list prices, not actual billing."
                    .to_string(),
                format!(
                    "Scope: {} sessions with recorded usage out of {} sessions in scope.",
                    usage_sessions, total_scoped_sessions
                ),
            ];
            if grouped_by_project {
                base_limitations.push(
                    "Sessions without a project link are excluded from project grouping."
                        .to_string(),
                );
            }
            if total_tokens > 0 {
                if let Some(top) = groups.first() {
                    let share = top.tokens as f64 / total_tokens as f64;
                    let average = 1.0 / groups.len() as f64;
                    if share >= 0.4 && share >= average * 1.8 {
                        let evidence = if let Some(model) = top.model.as_deref() {
                            session_ids_for_model_scoped(conn, model, &ctx, 5)?
                        } else if let Some(pid) = top.project_id {
                            session_ids_for_project_scoped(conn, pid, &ctx, 5)?
                        } else {
                            Vec::new()
                        };
                        let breakdown: Vec<InsightBreakdownRow> = groups
                            .iter()
                            .take(5)
                            .map(|g| InsightBreakdownRow {
                                key: g.key.clone(),
                                label: g.label.clone(),
                                current: if total_tokens > 0 {
                                    g.tokens as f64 / total_tokens as f64 * 100.0
                                } else {
                                    0.0
                                },
                                previous: None,
                                change_percent: None,
                                sample_size: g.sessions,
                                previous_sample_size: None,
                                coverage: None,
                                note: Some(format!("{} tokens", g.tokens)),
                            })
                            .collect();
                        drafts.push(DraftFinding {
                            insight_type: "token_concentration",
                            category: if grouped_by_project { "Projects" } else { "Models" },
                            title: format!(
                                "{} accounts for {:.0}% of recorded tokens in this period",
                                top.label,
                                share * 100.0
                            ),
                            summary: format!(
                                "{} recorded {:.1}% of input + output tokens across {} {} in scope. Equal share would be {:.1}%.",
                                top.label,
                                share * 100.0,
                                groups.len(),
                                if grouped_by_project { "projects" } else { "models" },
                                average * 100.0
                            ),
                            classification: "observed",
                            is_global: false,
                            project_id: top.project_id,
                            source: None,
                            model: top.model.clone(),
                            metric_value: Some(share * 100.0),
                            baseline_value: Some(average * 100.0),
                            sample_size: usage_sessions,
                            eligible_population: groups.len() as i64,
                            coverage,
                            evidence,
                            breakdown,
                            limitations: base_limitations.clone(),
                            composition_effect: false,
                            confidence_rationale: "Deterministic concentration of recorded usage tokens within the selected scope.".to_string(),
                            suggested_action: if grouped_by_project {
                                "Inspect the project's sessions and model mix.".to_string()
                            } else {
                                "Inspect sessions using this model and compare token accounting.".to_string()
                            },
                            verification_method: format!(
                                "Sum input + output tokens from recorded usage grouped by {} within the selected UTC date range and scope.",
                                group_kind
                            ),
                        });
                    }
                }
            }
            if total_cost > 0.0 {
                let mut by_cost = groups.clone();
                by_cost.sort_by(|a, b| {
                    b.cost
                        .partial_cmp(&a.cost)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                if let Some(top) = by_cost.first() {
                    let share = top.cost / total_cost;
                    let average = 1.0 / by_cost.len() as f64;
                    if share >= 0.4 && share >= average * 1.8 {
                        let evidence = if let Some(model) = top.model.as_deref() {
                            session_ids_for_model_scoped(conn, model, &ctx, 5)?
                        } else if let Some(pid) = top.project_id {
                            session_ids_for_project_scoped(conn, pid, &ctx, 5)?
                        } else {
                            Vec::new()
                        };
                        let breakdown: Vec<InsightBreakdownRow> = by_cost
                            .iter()
                            .take(5)
                            .map(|g| InsightBreakdownRow {
                                key: g.key.clone(),
                                label: g.label.clone(),
                                current: if total_cost > 0.0 {
                                    g.cost / total_cost * 100.0
                                } else {
                                    0.0
                                },
                                previous: None,
                                change_percent: None,
                                sample_size: g.sessions,
                                previous_sample_size: None,
                                coverage: None,
                                note: Some(format!("${:.2} estimated list-price cost", g.cost)),
                            })
                            .collect();
                        drafts.push(DraftFinding {
                            insight_type: "expenditure_concentration",
                            category: if grouped_by_project { "Projects" } else { "Models" },
                            title: format!(
                                "{} accounts for {:.0}% of estimated cost in this period",
                                top.label,
                                share * 100.0
                            ),
                            summary: format!(
                                "{} accounts for {:.1}% of estimated API-equivalent cost across {} {} in scope. Equal share would be {:.1}%. This is a modeled list-price estimate, not a bill.",
                                top.label,
                                share * 100.0,
                                by_cost.len(),
                                if grouped_by_project { "projects" } else { "models" },
                                average * 100.0
                            ),
                            classification: "observed",
                            is_global: false,
                            project_id: top.project_id,
                            source: None,
                            model: top.model.clone(),
                            metric_value: Some(share * 100.0),
                            baseline_value: Some(average * 100.0),
                            sample_size: usage_sessions,
                            eligible_population: by_cost.len() as i64,
                            coverage,
                            evidence,
                            breakdown,
                            limitations: base_limitations.clone(),
                            composition_effect: false,
                            confidence_rationale: "Deterministic concentration of estimated list-price cost within the selected scope.".to_string(),
                            suggested_action: "Inspect the sessions and token-type mix. Do not treat modeled list price as actual spend.".to_string(),
                            verification_method: "Sum estimated_cost_usd from recorded usage grouped within the selected UTC date range and scope.".to_string(),
                        });
                    }
                }
            }
        }
    }

    // 3. Unusually tool-intensive sessions.
    {
        let clause = session_scope_clause("s");
        let sql = format!(
            "SELECT s.id, s.tool_call_count, s.project_id, s.source_name
             FROM sessions s WHERE {clause}"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(named_params! {
            ":from": ctx.from.as_deref(),
            ":to": ctx.to.as_deref(),
            ":project": ctx.project_id,
            ":source": ctx.source.as_deref(),
        })?;
        let mut all: Vec<(String, i64, Option<i64>, String)> = Vec::new();
        while let Some(r) = rows.next()? {
            all.push((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?));
        }
        if all.len() as i64 >= min_period_sessions {
            let values: Vec<f64> = all.iter().map(|s| s.1 as f64).collect();
            let med = median(&values);
            let p90 = percentile(&values, 0.9);
            let threshold = p90.max(med * 2.0).max(10.0);
            let mut flagged: Vec<_> = all.iter().filter(|s| s.1 as f64 >= threshold).collect();
            flagged.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            if !flagged.is_empty() {
                let max = flagged.first().map(|s| s.1).unwrap_or(0);
                let evidence: Vec<EvidenceRef> = flagged
                    .iter()
                    .take(5)
                    .map(|s| EvidenceRef::session(s.0.clone(), Some(format!("{} tool calls", s.1))))
                    .collect();
                let top_project = ctx.project_id.or_else(|| flagged.first().and_then(|s| s.2));
                drafts.push(DraftFinding {
                    insight_type: "tool_intensive_sessions",
                    category: "Activity",
                    title: format!("{} sessions are unusually tool-intensive", flagged.len()),
                    summary: format!(
                        "{} of {} sessions in scope used at least {:.0} tool calls (median {:.1}, 90th percentile {:.1}; highest {}).",
                        flagged.len(),
                        all.len(),
                        threshold,
                        med,
                        p90,
                        max
                    ),
                    classification: "observed",
                    is_global: false,
                    project_id: top_project,
                    source: None,
                    model: None,
                    metric_value: Some(flagged.len() as f64),
                    baseline_value: Some(med),
                    sample_size: flagged.len() as i64,
                    eligible_population: all.len() as i64,
                    coverage: Some((flagged.len() as f64 / all.len() as f64).clamp(0.0, 1.0)),
                    evidence,
                    breakdown: Vec::new(),
                    limitations: vec![
                        "Threshold is relative to the selected scope; small scopes may not produce stable percentiles.".to_string(),
                        "High tool-call counts are not by themselves waste or failure.".to_string(),
                    ],
                    composition_effect: false,
                    confidence_rationale: "Threshold combines the 90th percentile, twice the median, and a minimum of 10 calls.".to_string(),
                    suggested_action: "Inspect these sessions for repeated tool loops or broad repository exploration.".to_string(),
                    verification_method: "Distribution of sessions.tool_call_count within the selected UTC date range and scope.".to_string(),
                });
            }
        }
    }

    // 4. Recurring tool errors.
    {
        let (comparable, cov_rows) = coverage_comparable(conn, &ctx, "tool_result", 0.80)?;
        if comparable {
            let min_calls = if ctx.is_filtered() { 10 } else { 20 };
            let clause = tool_scope_clause("tc", "s");
            let sql = format!(
                "SELECT tc.tool_name, COUNT(*), COALESCE(SUM(tc.is_error),0)
                 FROM tool_calls tc LEFT JOIN sessions s ON s.id = tc.session_id
                 WHERE {clause}
                 GROUP BY tc.tool_name
                 HAVING COUNT(*) >= :min_calls AND COALESCE(SUM(tc.is_error),0) >= 5
                 ORDER BY SUM(tc.is_error) DESC, tc.tool_name ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(named_params! {
                ":from": ctx.from.as_deref(),
                ":to": ctx.to.as_deref(),
                ":project": ctx.project_id,
                ":source": ctx.source.as_deref(),
                ":min_calls": min_calls,
            })?;
            let mut tools: Vec<(String, i64, i64)> = Vec::new();
            while let Some(r) = rows.next()? {
                tools.push((r.get(0)?, r.get(1)?, r.get(2)?));
            }
            let (total_calls, total_errors) = period_tool_error_stats(conn, &ctx)?;
            let overall_rate = if total_calls > 0 {
                total_errors as f64 / total_calls as f64
            } else {
                0.0
            };
            if let Some(top) = tools.first() {
                let rate = top.2 as f64 / top.1 as f64;
                if rate >= 0.15
                    && (tools.len() == 1 || overall_rate == 0.0 || rate >= overall_rate * 1.25)
                {
                    let evidence = error_session_ids_for_tool_scoped(conn, &top.0, &ctx, 5)?;
                    let mut breakdown = Vec::new();
                    let mut tool_coverage = None;
                    for source in sources_in_scope(conn, &ctx)? {
                        let src_ctx = ctx.with_source(&source);
                        let (calls, errors): (i64, i64) = conn.query_row(
                            &format!(
                                "SELECT COUNT(*), COALESCE(SUM(tc.is_error),0)
                                 FROM tool_calls tc LEFT JOIN sessions s ON s.id = tc.session_id
                                 WHERE tc.tool_name = :tool AND {clause}"
                            ),
                            named_params! {
                                ":tool": top.0,
                                ":from": ctx.from.as_deref(),
                                ":to": ctx.to.as_deref(),
                                ":project": ctx.project_id,
                                ":source": source,
                            },
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )?;
                        let cov = source_tool_result_coverage(conn, &ctx, &source)?;
                        let _ = src_ctx;
                        if calls > 0 {
                            if tool_coverage.is_none() {
                                tool_coverage = Some(cov);
                            }
                            breakdown.push(InsightBreakdownRow {
                                key: source.clone(),
                                label: crate::discovery::display_name_for(&source),
                                current: if calls > 0 {
                                    errors as f64 / calls as f64 * 100.0
                                } else {
                                    0.0
                                },
                                previous: None,
                                change_percent: None,
                                sample_size: calls,
                                previous_sample_size: None,
                                coverage: Some(cov),
                                note: Some(format!(
                                    "{} error signals; {:.0}% tool-result coverage",
                                    errors,
                                    cov * 100.0
                                )),
                            });
                        }
                    }
                    let mut limitations = vec![
                        "Error signals depend on recorded tool results and source-specific detection; missing results undercount errors.".to_string(),
                        "Rate threshold requires at least 10-20 recorded calls and 5 error signals.".to_string(),
                    ];
                    limitations.extend(coverage_limitations(&cov_rows));
                    drafts.push(DraftFinding {
                        insight_type: "recurring_tool_errors",
                        category: "Efficiency",
                        title: format!("{} failed in {:.0}% of recorded calls", top.0, rate * 100.0),
                        summary: format!(
                            "{} recorded {} error signals across {} calls ({:.1}% error rate) in scope, compared with {:.1}% across all scoped tool calls. This is based on recorded tool results, not inferred outcomes.",
                            top.0,
                            top.2,
                            top.1,
                            rate * 100.0,
                            overall_rate * 100.0
                        ),
                        classification: "observed",
                        is_global: false,
                        project_id: None,
                        source: None,
                        model: None,
                        metric_value: Some(rate * 100.0),
                        baseline_value: Some(overall_rate * 100.0),
                        sample_size: top.1,
                        eligible_population: total_calls,
                        coverage: tool_coverage,
                        evidence,
                        breakdown,
                        limitations,
                        composition_effect: false,
                        confidence_rationale: format!("Requires at least {} recorded calls and 5 error signals in the selected scope; cross-source comparison is only shown when telemetry coverage is comparable.", min_calls),
                        suggested_action: "Inspect failing sessions and verify tool inputs, environment, and permissions.".to_string(),
                        verification_method: "Count tool_calls rows with is_error = 1 grouped by tool_name within the selected UTC date range and scope.".to_string(),
                    });
                }
            }
        }
    }

    // 5 & 6. Period comparisons for tool calls/session and tokens/session with source stratification.
    {
        let (current_range, previous_range) = effective_comparison_range(range, today);
        let cur_ctx = ctx.with_range(&current_range);
        let prev_ctx = ctx.with_range(&previous_range);
        let (cs, ct, _, _, cur_days) = period_session_stats(conn, &cur_ctx)?;
        let (ps, pt, _, _, prev_days) = period_session_stats(conn, &prev_ctx)?;
        let sources = sources_in_scope(conn, &cur_ctx)?;

        // Tool calls per session.
        if cs >= min_period_sessions && ps >= min_period_sessions {
            let (comparable, cov_rows) = coverage_comparable(conn, &cur_ctx, "tool_result", 0.80)?;
            if comparable {
                let cur = ct as f64 / cs as f64;
                let prev = pt as f64 / ps as f64;
                if prev > 0.0 {
                    let change = (cur - prev) / prev * 100.0;
                    if change.abs() >= 20.0 {
                        let mut breakdown = Vec::new();
                        let mut strata_for_effect = Vec::new();
                        let mut mix_notes = Vec::new();
                        let mut coverage_map = HashMap::new();
                        for (s, _, cov) in &cov_rows {
                            coverage_map.insert(s.clone(), *cov);
                        }
                        for source in &sources {
                            let s_cur = cur_ctx.with_source(source);
                            let s_prev = prev_ctx.with_source(source);
                            let (c_s, t_s, _, _, _) = period_session_stats(conn, &s_cur)?;
                            let (p_s, p_pt, _, _, _) = period_session_stats(conn, &s_prev)?;
                            if c_s == 0 && p_s == 0 {
                                continue;
                            }
                            let c_val = if c_s > 0 {
                                t_s as f64 / c_s as f64
                            } else {
                                0.0
                            };
                            let p_val = if p_s > 0 {
                                p_pt as f64 / p_s as f64
                            } else {
                                0.0
                            };
                            let s_change = if p_val > 0.0 {
                                Some((c_val - p_val) / p_val * 100.0)
                            } else {
                                None
                            };
                            if c_s >= 3 && p_s >= 3 {
                                if let Some(ch) = s_change {
                                    strata_for_effect.push((source.clone(), ch, c_s + p_s));
                                }
                            }
                            let c_share = c_s as f64 / cs.max(1) as f64 * 100.0;
                            let p_share = p_s as f64 / ps.max(1) as f64 * 100.0;
                            if c_share >= 5.0 || p_share >= 5.0 {
                                mix_notes.push(format!(
                                    "{} session share: {:.1}% → {:.1}%.",
                                    crate::discovery::display_name_for(source),
                                    p_share,
                                    c_share
                                ));
                            }
                            breakdown.push(InsightBreakdownRow {
                                key: source.clone(),
                                label: crate::discovery::display_name_for(source),
                                current: c_val,
                                previous: Some(p_val),
                                change_percent: s_change,
                                sample_size: c_s,
                                previous_sample_size: Some(p_s),
                                coverage: coverage_map.get(source).copied(),
                                note: Some(format!(
                                    "{} → {} sessions; share {:.1}% → {:.1}%",
                                    p_s, c_s, p_share, c_share
                                )),
                            });
                        }
                        breakdown.sort_by_key(|row| std::cmp::Reverse(row.sample_size));
                        let (composition, mut comp_notes) =
                            detect_composition_effect(change, &strata_for_effect);
                        let direction = if change >= 0.0 {
                            "increased"
                        } else {
                            "decreased"
                        };
                        let mut limitations = vec![
                            "Aggregate change can reflect source mix changes as well as behavior changes; see source breakdown.".to_string(),
                            "Tool calls are recorded counts; sources without tool telemetry are not comparable.".to_string(),
                        ];
                        limitations.extend(coverage_limitations(&cov_rows));
                        limitations.append(&mut comp_notes);
                        limitations.extend(mix_notes);
                        let evidence = recent_session_ids_scoped(conn, &cur_ctx, 5)?;
                        drafts.push(DraftFinding {
                            insight_type: "tool_calls_per_session_change",
                            category: "Activity",
                            title: format!("Tool calls per session {} by {:.0}%", direction, change.abs()),
                            summary: format!(
                                "{:.1} tool calls per session in the recent period ({} sessions) versus {:.1} in the comparison period ({} sessions). Source-stratified results are included below; this does not establish causality.",
                                cur, cs, prev, ps
                            ),
                            classification: "observed",
                            is_global: false,
                            project_id: ctx.project_id,
                            source: ctx.source.clone(),
                            model: None,
                            metric_value: Some(cur),
                            baseline_value: Some(prev),
                            sample_size: cs,
                            eligible_population: cs + ps,
                            coverage: None,
                            evidence,
                            breakdown,
                            limitations,
                            composition_effect: composition,
                            confidence_rationale: format!("Both periods contain at least {} sessions ({} recent, {} earlier) in scope.", min_period_sessions, cs, ps),
                            suggested_action: "Inspect recent sessions and the source breakdown before changing workflow assumptions.".to_string(),
                            verification_method: "Compare equal-length consecutive UTC periods within the selected scope; tool_calls_per_session = sum(tool_call_count) / sessions.".to_string(),
                        });
                    }
                }
            }
        }

        // Tokens per session.
        if cs >= min_period_sessions && ps >= min_period_sessions {
            let (comparable, cov_rows) = coverage_comparable(conn, &cur_ctx, "token", 0.80)?;
            if comparable {
                let cur_usage = period_usage_stats(conn, &cur_ctx)?;
                let prev_usage = period_usage_stats(conn, &prev_ctx)?;
                let cur = cur_usage.input_output as f64 / cs as f64;
                let prev = prev_usage.input_output as f64 / ps as f64;
                if prev > 0.0 {
                    let change = (cur - prev) / prev * 100.0;
                    if change.abs() >= 25.0 {
                        let mut breakdown = Vec::new();
                        let mut strata_for_effect = Vec::new();
                        let mut coverage_map = HashMap::new();
                        for (s, _, cov) in &cov_rows {
                            coverage_map.insert(s.clone(), *cov);
                        }
                        for source in &sources {
                            let s_cur = cur_ctx.with_source(source);
                            let s_prev = prev_ctx.with_source(source);
                            let (c_s, _, _, _, _) = period_session_stats(conn, &s_cur)?;
                            let (p_s, _, _, _, _) = period_session_stats(conn, &s_prev)?;
                            if c_s == 0 && p_s == 0 {
                                continue;
                            }
                            let c_usage = period_usage_stats(conn, &s_cur)?;
                            let p_usage = period_usage_stats(conn, &s_prev)?;
                            let c_val = if c_s > 0 {
                                c_usage.input_output as f64 / c_s as f64
                            } else {
                                0.0
                            };
                            let p_val = if p_s > 0 {
                                p_usage.input_output as f64 / p_s as f64
                            } else {
                                0.0
                            };
                            let s_change = if p_val > 0.0 {
                                Some((c_val - p_val) / p_val * 100.0)
                            } else {
                                None
                            };
                            if c_s >= 3 && p_s >= 3 {
                                if let Some(ch) = s_change {
                                    strata_for_effect.push((source.clone(), ch, c_s + p_s));
                                }
                            }
                            breakdown.push(InsightBreakdownRow {
                                key: source.clone(),
                                label: crate::discovery::display_name_for(source),
                                current: c_val,
                                previous: Some(p_val),
                                change_percent: s_change,
                                sample_size: c_s,
                                previous_sample_size: Some(p_s),
                                coverage: coverage_map.get(source).copied(),
                                note: Some(format!("{} → {} sessions", p_s, c_s)),
                            });
                        }
                        breakdown.sort_by_key(|row| std::cmp::Reverse(row.sample_size));
                        let (composition, comp_notes) =
                            detect_composition_effect(change, &strata_for_effect);
                        let direction = if change >= 0.0 {
                            "increased"
                        } else {
                            "decreased"
                        };
                        let mut limitations = vec![
                            "Tokens are recorded input + output tokens, not billing; cache reads and writes are reported separately in usage accounting.".to_string(),
                            "Token telemetry coverage differs by source; comparisons are suppressed when coverage is incomparable.".to_string(),
                        ];
                        limitations.extend(coverage_limitations(&cov_rows));
                        limitations.extend(comp_notes);
                        let evidence = recent_session_ids_scoped(conn, &cur_ctx, 5)?;
                        drafts.push(DraftFinding {
                            insight_type: "tokens_per_session_change",
                            category: "Activity",
                            title: format!("Recorded tokens per session {} by {:.0}%", direction, change.abs()),
                            summary: format!(
                                "{:.0} input + output tokens per session in the recent period versus {:.0} in the comparison period. Token counts are recorded usage, not billing. Source-stratified results are included below.",
                                cur, prev
                            ),
                            classification: "observed",
                            is_global: false,
                            project_id: ctx.project_id,
                            source: ctx.source.clone(),
                            model: None,
                            metric_value: Some(cur),
                            baseline_value: Some(prev),
                            sample_size: cs,
                            eligible_population: cs + ps,
                            coverage: None,
                            evidence,
                            breakdown,
                            limitations,
                            composition_effect: composition,
                            confidence_rationale: format!("Both periods contain at least {} sessions and comparable token telemetry coverage in scope.", min_period_sessions),
                            suggested_action: "Inspect recent sessions, source coverage and model mix before drawing conclusions.".to_string(),
                            verification_method: "Compare equal-length consecutive UTC periods using recorded usage input + output tokens divided by sessions within the selected scope.".to_string(),
                        });
                    }
                }
            }
        }

        // Error signals per tool call.
        {
            let (calls_c, errs_c) = period_tool_error_stats(conn, &cur_ctx)?;
            let (calls_p, errs_p) = period_tool_error_stats(conn, &prev_ctx)?;
            if calls_c >= min_period_sessions && calls_p >= min_period_sessions {
                let (comparable, cov_rows) =
                    coverage_comparable(conn, &cur_ctx, "tool_result", 0.80)?;
                if comparable {
                    let cur_rate = errs_c as f64 / calls_c as f64;
                    let prev_rate = errs_p as f64 / calls_p as f64;
                    if prev_rate > 0.0 {
                        let change = (cur_rate - prev_rate) / prev_rate * 100.0;
                        if change.abs() >= 20.0 {
                            let mut breakdown = Vec::new();
                            let mut strata_for_effect = Vec::new();
                            let mut coverage_map = HashMap::new();
                            for (s, _, cov) in &cov_rows {
                                coverage_map.insert(s.clone(), *cov);
                            }
                            for source in &sources {
                                let s_cur = cur_ctx.with_source(source);
                                let s_prev = prev_ctx.with_source(source);
                                let (calls_s_c, errs_s_c) = period_tool_error_stats(conn, &s_cur)?;
                                let (calls_s_p, errs_s_p) = period_tool_error_stats(conn, &s_prev)?;
                                if calls_s_c == 0 && calls_s_p == 0 {
                                    continue;
                                }
                                let c_val = if calls_s_c > 0 {
                                    errs_s_c as f64 / calls_s_c as f64 * 100.0
                                } else {
                                    0.0
                                };
                                let p_val = if calls_s_p > 0 {
                                    errs_s_p as f64 / calls_s_p as f64 * 100.0
                                } else {
                                    0.0
                                };
                                let s_change = if p_val > 0.0 {
                                    Some((c_val - p_val) / p_val * 100.0)
                                } else {
                                    None
                                };
                                if calls_s_c >= 20 && calls_s_p >= 20 {
                                    if let Some(ch) = s_change {
                                        strata_for_effect.push((
                                            source.clone(),
                                            ch,
                                            calls_s_c + calls_s_p,
                                        ));
                                    }
                                }
                                breakdown.push(InsightBreakdownRow {
                                    key: source.clone(),
                                    label: crate::discovery::display_name_for(source),
                                    current: c_val,
                                    previous: Some(p_val),
                                    change_percent: s_change,
                                    sample_size: calls_s_c,
                                    previous_sample_size: Some(calls_s_p),
                                    coverage: coverage_map.get(source).copied(),
                                    note: Some(format!(
                                        "{} → {} calls; {} → {} error signals",
                                        calls_s_p, calls_s_c, errs_s_p, errs_s_c
                                    )),
                                });
                            }
                            breakdown.sort_by_key(|row| std::cmp::Reverse(row.sample_size));
                            let (composition, comp_notes) =
                                detect_composition_effect(change, &strata_for_effect);
                            let direction = if change >= 0.0 {
                                "increased"
                            } else {
                                "decreased"
                            };
                            let mut limitations = vec![
                                "Error signals depend on source-specific detection and recorded tool results; cross-source error rankings are suppressed when coverage is incomparable.".to_string(),
                            ];
                            limitations.extend(coverage_limitations(&cov_rows));
                            limitations.extend(comp_notes);
                            let evidence = error_session_ids_scoped(conn, &cur_ctx, 5)?;
                            drafts.push(DraftFinding {
                                insight_type: "errors_per_tool_call_change",
                                category: "Efficiency",
                                title: format!("Error signals per tool call {} by {:.0}%", direction, change.abs()),
                                summary: format!(
                                    "{:.2}% of scoped tool calls recorded an error signal in the recent period ({} errors / {} calls) versus {:.2}% earlier ({} / {}). Source-stratified results are included below.",
                                    cur_rate * 100.0, errs_c, calls_c, prev_rate * 100.0, errs_p, calls_p
                                ),
                                classification: "observed",
                                is_global: false,
                                project_id: ctx.project_id,
                                source: ctx.source.clone(),
                                model: None,
                                metric_value: Some(cur_rate * 100.0),
                                baseline_value: Some(prev_rate * 100.0),
                                sample_size: calls_c,
                                eligible_population: calls_c + calls_p,
                                coverage: cov_rows.first().map(|r| r.2),
                                evidence,
                                breakdown,
                                limitations,
                                composition_effect: composition,
                                confidence_rationale: "Both periods have at least the minimum number of recorded tool calls in scope and comparable tool-result coverage across sources.".to_string(),
                                suggested_action: "Inspect failing sessions and source telemetry coverage before attributing reliability changes.".to_string(),
                                verification_method: "Count tool_calls and is_error signals in equal-length consecutive UTC periods within the selected scope; rate = errors / calls.".to_string(),
                            });
                        }
                    }
                }
            }
        }

        // Session activity (sessions per day).
        if cs >= min_period_sessions && ps >= min_period_sessions {
            let (comparable, cov_rows) = coverage_comparable(conn, &cur_ctx, "timestamp", 0.85)?;
            if comparable {
                let cur_days_n = cur_days.max(1) as f64;
                let prev_days_n = prev_days.max(1) as f64;
                let cur = cs as f64 / cur_days_n;
                let prev = ps as f64 / prev_days_n;
                if prev > 0.0 {
                    let change = (cur - prev) / prev * 100.0;
                    if change.abs() >= 20.0 {
                        let mut breakdown = Vec::new();
                        let mut strata_for_effect = Vec::new();
                        for source in &sources {
                            let s_cur = cur_ctx.with_source(source);
                            let s_prev = prev_ctx.with_source(source);
                            let (c_s, _, _, _, c_days) = period_session_stats(conn, &s_cur)?;
                            let (p_s, _, _, _, p_days) = period_session_stats(conn, &s_prev)?;
                            if c_s == 0 && p_s == 0 {
                                continue;
                            }
                            let c_val = if c_days > 0 {
                                c_s as f64 / c_days as f64
                            } else {
                                0.0
                            };
                            let p_val = if p_days > 0 {
                                p_s as f64 / p_days as f64
                            } else {
                                0.0
                            };
                            let s_change = if p_val > 0.0 {
                                Some((c_val - p_val) / p_val * 100.0)
                            } else {
                                None
                            };
                            if c_s >= 3 && p_s >= 3 {
                                if let Some(ch) = s_change {
                                    strata_for_effect.push((source.clone(), ch, c_s + p_s));
                                }
                            }
                            breakdown.push(InsightBreakdownRow {
                                key: source.clone(),
                                label: crate::discovery::display_name_for(source),
                                current: c_val,
                                previous: Some(p_val),
                                change_percent: s_change,
                                sample_size: c_s,
                                previous_sample_size: Some(p_s),
                                coverage: cov_rows.iter().find(|r| r.0 == *source).map(|r| r.2),
                                note: Some(format!(
                                    "{} → {} sessions; {} → {} active days",
                                    p_s, c_s, p_days, c_days
                                )),
                            });
                        }
                        breakdown.sort_by_key(|row| std::cmp::Reverse(row.sample_size));
                        let (composition, comp_notes) =
                            detect_composition_effect(change, &strata_for_effect);
                        let direction = if change >= 0.0 {
                            "increased"
                        } else {
                            "decreased"
                        };
                        let mut limitations = vec![
                            "Sessions without timestamps are excluded from dated activity comparisons.".to_string(),
                        ];
                        limitations.extend(coverage_limitations(&cov_rows));
                        limitations.extend(comp_notes);
                        let evidence = recent_session_ids_scoped(conn, &cur_ctx, 5)?;
                        drafts.push(DraftFinding {
                            insight_type: "session_activity_change",
                            category: "Activity",
                            title: format!("Session activity {} by {:.0}%", direction, change.abs()),
                            summary: format!(
                                "{:.2} sessions per active day in the recent period ({} sessions over {} active days) versus {:.2} earlier ({} sessions over {} active days).",
                                cur, cs, cur_days, prev, ps, prev_days
                            ),
                            classification: "observed",
                            is_global: false,
                            project_id: ctx.project_id,
                            source: ctx.source.clone(),
                            model: None,
                            metric_value: Some(cur),
                            baseline_value: Some(prev),
                            sample_size: cs,
                            eligible_population: cs + ps,
                            coverage: None,
                            evidence,
                            breakdown,
                            limitations,
                            composition_effect: composition,
                            confidence_rationale: "Both periods contain at least the minimum number of dated sessions in scope and comparable timestamp coverage.".to_string(),
                            suggested_action: "Inspect the source breakdown and activity dates before interpreting this as a behavior change.".to_string(),
                            verification_method: "Sessions started in each UTC period divided by distinct active days within that period, scoped to the selected filters.".to_string(),
                        });
                    }
                }
            }
        }

        // Model usage share change (aggregate and within-source).
        {
            let (comparable, cov_rows) = coverage_comparable(conn, &cur_ctx, "token", 0.80)?;
            if comparable {
                let load_model_tokens = |c: &ScopeCtx| -> Result<HashMap<String, i64>> {
                    let clause = usage_scope_clause("mu", "s");
                    let sql = format!(
                        "SELECT mu.model, COALESCE(SUM(mu.input_tokens + mu.output_tokens + mu.cache_read_tokens + mu.cache_write_tokens),0)
                         FROM model_usage mu JOIN sessions s ON s.id = mu.session_id
                         WHERE {clause} GROUP BY mu.model"
                    );
                    let mut stmt = conn.prepare(&sql)?;
                    let mut rows = stmt.query(named_params! {
                        ":from": c.from.as_deref(),
                        ":to": c.to.as_deref(),
                        ":project": c.project_id,
                        ":source": c.source.as_deref(),
                    })?;
                    let mut map = HashMap::new();
                    while let Some(r) = rows.next()? {
                        map.insert(r.get::<_, String>(0)?, r.get::<_, i64>(1)?);
                    }
                    Ok(map)
                };
                let cur_models = load_model_tokens(&cur_ctx)?;
                let prev_models = load_model_tokens(&prev_ctx)?;
                let cur_total: i64 = cur_models.values().sum();
                let prev_total: i64 = prev_models.values().sum();
                if cur_total > 0 && prev_total > 0 {
                    let mut models: BTreeSet<String> = BTreeSet::new();
                    models.extend(cur_models.keys().cloned());
                    models.extend(prev_models.keys().cloned());
                    let mut best: Option<(String, f64, f64, f64)> = None;
                    for model in models {
                        let c =
                            *cur_models.get(&model).unwrap_or(&0) as f64 / cur_total as f64 * 100.0;
                        let p = *prev_models.get(&model).unwrap_or(&0) as f64 / prev_total as f64
                            * 100.0;
                        let diff = c - p;
                        if (c + p) < 5.0 && diff.abs() < 10.0 {
                            continue;
                        }
                        if best
                            .as_ref()
                            .map(|b| diff.abs() > b.3.abs())
                            .unwrap_or(true)
                        {
                            best = Some((model, c, p, diff));
                        }
                    }
                    if let Some((model, c_share, p_share, diff)) = best {
                        if diff.abs() >= 10.0 {
                            let mut breakdown = Vec::new();
                            let mut strata_for_effect = Vec::new();
                            let mut coverage_map = HashMap::new();
                            for (s, _, cov) in &cov_rows {
                                coverage_map.insert(s.clone(), *cov);
                            }
                            for source in &sources {
                                let s_cur = cur_ctx.with_source(source);
                                let s_prev = prev_ctx.with_source(source);
                                let m_cur = load_model_tokens(&s_cur)?;
                                let m_prev = load_model_tokens(&s_prev)?;
                                let tot_cur: i64 = m_cur.values().sum();
                                let tot_prev: i64 = m_prev.values().sum();
                                if tot_cur == 0 && tot_prev == 0 {
                                    continue;
                                }
                                let c_val = if tot_cur > 0 {
                                    *m_cur.get(&model).unwrap_or(&0) as f64 / tot_cur as f64 * 100.0
                                } else {
                                    0.0
                                };
                                let p_val = if tot_prev > 0 {
                                    *m_prev.get(&model).unwrap_or(&0) as f64 / tot_prev as f64
                                        * 100.0
                                } else {
                                    0.0
                                };
                                let s_diff = c_val - p_val;
                                if tot_cur >= 1000 && tot_prev >= 1000 {
                                    strata_for_effect.push((
                                        source.clone(),
                                        s_diff,
                                        tot_cur + tot_prev,
                                    ));
                                }
                                breakdown.push(InsightBreakdownRow {
                                    key: source.clone(),
                                    label: crate::discovery::display_name_for(source),
                                    current: c_val,
                                    previous: Some(p_val),
                                    change_percent: Some(s_diff),
                                    sample_size: tot_cur,
                                    previous_sample_size: Some(tot_prev),
                                    coverage: coverage_map.get(source).copied(),
                                    note: Some(format!(
                                        "share change {:.1} percentage points; tokens {} → {}",
                                        s_diff, tot_prev, tot_cur
                                    )),
                                });
                            }
                            breakdown.sort_by_key(|row| std::cmp::Reverse(row.sample_size));
                            let (composition, comp_notes) =
                                detect_composition_effect(diff, &strata_for_effect);
                            let direction = if diff >= 0.0 {
                                "increased"
                            } else {
                                "decreased"
                            };
                            let mut limitations = vec![
                                "Token share uses recorded input + output tokens from recorded usage; it is not billing and excludes cache reads/writes.".to_string(),
                                "Cross-source comparisons are suppressed when token telemetry coverage is incomparable.".to_string(),
                            ];
                            limitations.extend(coverage_limitations(&cov_rows));
                            limitations.extend(comp_notes);
                            let evidence = session_ids_for_model_scoped(conn, &model, &cur_ctx, 5)?;
                            drafts.push(DraftFinding {
                                insight_type: "model_usage_share_change",
                                category: "Models",
                                title: format!("{} token share {} by {:.1} percentage points", model, direction, diff.abs()),
                                summary: format!(
                                    "{} accounted for {:.1}% of recorded input + output tokens in the recent period versus {:.1}% in the comparison period. Source-stratified shares are included below.",
                                    model, c_share, p_share
                                ),
                                classification: "observed",
                                is_global: false,
                                project_id: ctx.project_id,
                                source: ctx.source.clone(),
                                model: Some(model),
                                metric_value: Some(c_share),
                                baseline_value: Some(p_share),
                                sample_size: cur_total,
                                eligible_population: cur_total + prev_total,
                                coverage: None,
                                evidence,
                                breakdown,
                                limitations,
                                composition_effect: composition,
                                confidence_rationale: "Both periods contain recorded tokens for this scope and comparable token telemetry coverage across sources.".to_string(),
                                suggested_action: "Inspect sessions using this model and the source breakdown before assuming a routing or model preference change.".to_string(),
                                verification_method: "Compute each model's share of recorded input + output tokens in equal-length consecutive UTC periods within scope, aggregate and per source.".to_string(),
                            });
                        }
                    }
                }
            }
        }

        // 7. Growth in multi-model sessions.
        {
            let (cs2, cm) = period_multi_model(conn, &cur_ctx)?;
            let (ps2, pm) = period_multi_model(conn, &prev_ctx)?;
            if cs2 >= min_period_sessions && ps2 >= min_period_sessions && cm >= 2 {
                let current_share = cm as f64 / cs2 as f64 * 100.0;
                let previous_share = pm as f64 / ps2 as f64 * 100.0;
                let change = current_share - previous_share;
                if change.abs() >= 5.0 {
                    let evidence = multi_model_session_ids_scoped(conn, &cur_ctx, 5)?;
                    let direction = if change >= 0.0 {
                        "increased"
                    } else {
                        "decreased"
                    };
                    let mut breakdown = Vec::new();
                    for source in &sources {
                        let (c_s, m_c) = period_multi_model(conn, &cur_ctx.with_source(source))?;
                        let (p_s, m_p) = period_multi_model(conn, &prev_ctx.with_source(source))?;
                        if c_s == 0 && p_s == 0 {
                            continue;
                        }
                        let c_val = if c_s > 0 {
                            m_c as f64 / c_s as f64 * 100.0
                        } else {
                            0.0
                        };
                        let p_val = if p_s > 0 {
                            m_p as f64 / p_s as f64 * 100.0
                        } else {
                            0.0
                        };
                        breakdown.push(InsightBreakdownRow {
                            key: source.clone(),
                            label: crate::discovery::display_name_for(source),
                            current: c_val,
                            previous: Some(p_val),
                            change_percent: Some(c_val - p_val),
                            sample_size: c_s,
                            previous_sample_size: Some(p_s),
                            coverage: None,
                            note: Some(format!("{} → {} multi-model sessions", m_p, m_c)),
                        });
                    }
                    breakdown.sort_by_key(|row| std::cmp::Reverse(row.sample_size));
                    drafts.push(DraftFinding {
                        insight_type: "multi_model_session_growth",
                        category: "Models",
                        title: format!("Multi-model sessions {} by {:.1} percentage points", direction, change.abs()),
                        summary: format!(
                            "{:.1}% of recent sessions in scope used more than one model ({}/{}) versus {:.1}% earlier ({}/{}).",
                            current_share, cm, cs2, previous_share, pm, ps2
                        ),
                        classification: "observed",
                        is_global: false,
                        project_id: ctx.project_id,
                        source: ctx.source.clone(),
                        model: None,
                        metric_value: Some(current_share),
                        baseline_value: Some(previous_share),
                        sample_size: cs2,
                        eligible_population: cs2 + ps2,
                        coverage: Some((cm as f64 / cs2.max(1) as f64).clamp(0.0, 1.0)),
                        evidence,
                        breakdown,
                        limitations: vec![
                            "Model usage depends on recorded usage rows; sources without model telemetry cannot contribute.".to_string(),
                        ],
                        composition_effect: false,
                        confidence_rationale: "Both periods contain at least the minimum number of sessions in scope and the recent period has at least 2 multi-model sessions.".to_string(),
                        suggested_action: "Inspect multi-model sessions to understand routing or model-switching patterns.".to_string(),
                        verification_method: "Compare the share of sessions with more than one distinct model in recorded usage across equal-length UTC periods within scope.".to_string(),
                    });
                }
            }
        }

        // 8. Significant changes in source usage share (inherently global).
        if !ctx.is_filtered() && cs >= 20 && ps >= 20 {
            let current_sources = source_session_counts_scoped(conn, &cur_ctx)?;
            let previous_sources = source_session_counts_scoped(conn, &prev_ctx)?;
            let mut names: BTreeSet<String> = BTreeSet::new();
            names.extend(current_sources.keys().cloned());
            names.extend(previous_sources.keys().cloned());
            let mut best: Option<(String, f64, f64, f64)> = None;
            for name in &names {
                let c = *current_sources.get(name).unwrap_or(&0);
                let p = *previous_sources.get(name).unwrap_or(&0);
                if c + p < 10 {
                    continue;
                }
                let c_share = c as f64 / cs as f64 * 100.0;
                let p_share = p as f64 / ps as f64 * 100.0;
                let diff = c_share - p_share;
                if best
                    .as_ref()
                    .map(|b| diff.abs() > b.3.abs())
                    .unwrap_or(true)
                {
                    best = Some((name.clone(), c_share, p_share, diff));
                }
            }
            if let Some((name, c_share, p_share, diff)) = best {
                if diff.abs() >= 10.0 {
                    let direction = if diff >= 0.0 {
                        "increased"
                    } else {
                        "decreased"
                    };
                    let evidence = vec![EvidenceRef::source(
                        name.clone(),
                        Some(format!("{:.1}% vs {:.1}% of sessions", c_share, p_share)),
                    )];
                    let breakdown: Vec<InsightBreakdownRow> = names
                        .iter()
                        .map(|n| {
                            let c = *current_sources.get(n).unwrap_or(&0);
                            let p = *previous_sources.get(n).unwrap_or(&0);
                            let cs_share = c as f64 / cs as f64 * 100.0;
                            let ps_share = p as f64 / ps as f64 * 100.0;
                            InsightBreakdownRow {
                                key: n.clone(),
                                label: crate::discovery::display_name_for(n),
                                current: cs_share,
                                previous: Some(ps_share),
                                change_percent: Some(cs_share - ps_share),
                                sample_size: c,
                                previous_sample_size: Some(p),
                                coverage: None,
                                note: Some(format!(
                                    "share change {:.1} percentage points",
                                    cs_share - ps_share
                                )),
                            }
                        })
                        .collect();
                    drafts.push(DraftFinding {
                        insight_type: "source_usage_share_change",
                        category: "Activity",
                        title: format!(
                            "{} session share {} by {:.1} percentage points",
                            crate::discovery::display_name_for(&name),
                            direction,
                            diff.abs()
                        ),
                        summary: format!(
                            "{} accounted for {:.1}% of recent sessions versus {:.1}% in the comparison period. A share change is not evidence that another agent was abandoned or replaced.",
                            crate::discovery::display_name_for(&name),
                            c_share,
                            p_share
                        ),
                        classification: "observed",
                        is_global: true,
                        project_id: None,
                        source: Some(name),
                        model: None,
                        metric_value: Some(c_share),
                        baseline_value: Some(p_share),
                        sample_size: cs,
                        eligible_population: cs + ps,
                        coverage: None,
                        evidence,
                        breakdown,
                        limitations: vec![
                            "This is a global comparison across all sources and is hidden in project/source-filtered views.".to_string(),
                            "Source share changes can reflect data ingestion coverage and telemetry differences, not only developer behavior.".to_string(),
                        ],
                        composition_effect: false,
                        confidence_rationale: "Both periods contain at least 20 sessions; the source has at least 10 combined sessions.".to_string(),
                        suggested_action: "Inspect recent sessions for this source and check source ingestion coverage.".to_string(),
                        verification_method: "Compare source session shares across equal-length UTC periods globally.".to_string(),
                    });
                }
            }
        }
    }

    // 5. Returning projects (scoped active dates).
    {
        let project_dates = load_project_dates_scoped(conn, &ctx)?;
        let mut returning: Vec<(i64, i64, String)> = Vec::new();
        let mut eligible = 0i64;
        for (pid, dates) in &project_dates {
            if dates.len() < 2 {
                continue;
            }
            eligible += 1;
            let mut prev: Option<NaiveDate> = None;
            let mut gap = 0i64;
            for d in dates {
                if let Some(date) = parse_day(d) {
                    if let Some(p) = prev {
                        gap = gap.max((date - p).num_days());
                    }
                    prev = Some(date);
                }
            }
            if gap >= RETURNING_GAP_DAYS {
                let name = project_name(conn, *pid)?;
                returning.push((*pid, gap, name));
            }
        }
        let min_eligible = if ctx.is_filtered() { 1 } else { 3 };
        if !returning.is_empty() && eligible >= min_eligible {
            returning.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.2.cmp(&b.2)));
            let evidence: Vec<EvidenceRef> = returning
                .iter()
                .take(5)
                .map(|(pid, gap, name)| {
                    EvidenceRef::project(
                        *pid,
                        Some(format!("{} had a {}-day inactivity gap", name, gap)),
                    )
                })
                .collect();
            drafts.push(DraftFinding {
                insight_type: "returning_projects",
                category: "Projects",
                title: format!("{} projects show returning activity", returning.len()),
                summary: format!(
                    "{} of {} projects in scope with at least two active days had an inactivity gap of {} days or more between observed active days.",
                    returning.len(),
                    eligible,
                    RETURNING_GAP_DAYS
                ),
                classification: "observed",
                is_global: false,
                project_id: returning.first().map(|r| r.0),
                source: None,
                model: None,
                metric_value: Some(returning.len() as f64),
                baseline_value: Some(eligible as f64),
                sample_size: eligible,
                eligible_population: project_dates.len() as i64,
                coverage: Some((returning.len() as f64 / eligible.max(1) as f64).clamp(0.0, 1.0)),
                evidence,
                breakdown: Vec::new(),
                limitations: vec![
                    "Returning is defined explicitly as at least one inactivity gap of 60 days between observed active days within the selected scope.".to_string(),
                    "Inactivity gaps depend on recorded session timestamps and the selected date range.".to_string(),
                ],
                composition_effect: false,
                confidence_rationale: "Returning is defined explicitly as at least one inactivity gap of 60 days between observed active days in scope.".to_string(),
                suggested_action: "Inspect these projects to understand restart patterns.".to_string(),
                verification_method: "Sort distinct active UTC dates per project within the selected scope and measure the longest gap.".to_string(),
            });
        }
    }

    // 6. Historical projects eligible for reassessment.
    {
        let project_dates = load_project_dates_scoped(conn, &ctx)?;
        let mut candidates: Vec<(i64, String, i64)> = Vec::new();
        let threshold_day = day_string(today - Duration::days(90));
        for (pid, dates) in &project_dates {
            let Some(last) = dates.iter().next_back() else {
                continue;
            };
            if last.as_str() > threshold_day.as_str() {
                continue;
            }
            let scoped = ScopeCtx {
                project_id: Some(*pid),
                ..ctx.clone()
            };
            let (sessions, _, _, _, _) = period_session_stats(conn, &scoped)?;
            if sessions >= 5 {
                candidates.push((*pid, project_name(conn, *pid)?, sessions));
            }
        }
        let min_projects = if ctx.is_filtered() { 1 } else { 3 };
        if !candidates.is_empty() && project_dates.len() >= min_projects {
            candidates.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.1.cmp(&b.1)));
            let evidence: Vec<EvidenceRef> = candidates
                .iter()
                .take(5)
                .map(|(pid, name, sessions)| {
                    EvidenceRef::project(
                        *pid,
                        Some(format!(
                            "{} has {} recorded sessions in scope",
                            name, sessions
                        )),
                    )
                })
                .collect();
            drafts.push(DraftFinding {
                insight_type: "reassessment_candidates",
                category: "Projects",
                title: format!("{} historical projects are inactive for 90+ days", candidates.len()),
                summary: format!(
                    "{} projects with at least 5 recorded sessions in scope have no observed activity in the selected scope during the last 90 UTC days. Inactivity is an observed signal and does not imply abandonment or completion.",
                    candidates.len()
                ),
                classification: "observed",
                is_global: false,
                project_id: candidates.first().map(|c| c.0),
                source: None,
                model: None,
                metric_value: Some(candidates.len() as f64),
                baseline_value: Some(project_dates.len() as f64),
                sample_size: candidates.len() as i64,
                eligible_population: project_dates.len() as i64,
                coverage: None,
                evidence,
                breakdown: Vec::new(),
                limitations: vec![
                    "Inactivity is measured within the selected scope and date range and does not imply abandonment or completion.".to_string(),
                ],
                composition_effect: false,
                confidence_rationale: "Uses a 90-day inactivity threshold and at least 5 recorded sessions in scope.".to_string(),
                suggested_action: "Review these projects before deciding whether to archive or revisit them.".to_string(),
                verification_method: "Last observed UTC session date per project within scope compared with today's UTC date.".to_string(),
            });
        }
    }

    // 9. Repeated identical tool invocations within sessions.
    {
        let clause = event_scope_clause("e", "s");
        let sql = format!(
            "SELECT e.session_id, e.tool_name, COUNT(*)
             FROM events e JOIN sessions s ON s.id = e.session_id
             WHERE e.event_type = 'tool_use' AND e.tool_name IS NOT NULL AND e.content IS NOT NULL AND e.content != ''
               AND lower(e.tool_name) NOT GLOB '*plan*' AND lower(e.tool_name) NOT GLOB '*todo*'
               AND lower(e.tool_name) NOT GLOB '*board*' AND lower(e.tool_name) NOT GLOB '*status*'
               AND lower(e.tool_name) NOT GLOB '*output*' AND lower(e.tool_name) NOT GLOB '*wait*'
               AND {clause}
             GROUP BY e.session_id, e.tool_name, e.content
             HAVING COUNT(*) >= 3
             ORDER BY COUNT(*) DESC, e.session_id ASC
             LIMIT 5"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(named_params! {
            ":from": ctx.from.as_deref(),
            ":to": ctx.to.as_deref(),
            ":project": ctx.project_id,
            ":source": ctx.source.as_deref(),
        })?;
        let mut groups: Vec<(String, String, i64)> = Vec::new();
        while let Some(r) = rows.next()? {
            groups.push((r.get(0)?, r.get(1)?, r.get(2)?));
        }
        // One entry per session: the title counts sessions.
        let mut seen: std::collections::HashSet<String> = Default::default();
        groups.retain(|(sid, _, _)| seen.insert(sid.clone()));
        let (total_sessions, _, _, _, _) = period_session_stats(conn, &ctx)?;
        if !groups.is_empty() && total_sessions >= min_period_sessions {
            let evidence: Vec<EvidenceRef> = groups
                .iter()
                .map(|(sid, tool, count)| {
                    EvidenceRef::session(
                        sid.clone(),
                        Some(format!(
                            "{} invoked {} times with identical arguments",
                            tool, count
                        )),
                    )
                })
                .collect();
            let max_count = groups.iter().map(|g| g.2).max().unwrap_or(0);
            drafts.push(DraftFinding {
                insight_type: "repeated_identical_tool_invocations",
                category: "Efficiency",
                title: format!("{} sessions repeat identical tool calls", groups.len()),
                summary: format!(
                    "At least {} sessions in scope invoked the same tool with identical recorded arguments 3 or more times (highest repeat count {}). Repeated activity is not automatically waste.",
                    groups.len(),
                    max_count
                ),
                classification: "observed",
                is_global: false,
                project_id: ctx.project_id,
                source: ctx.source.clone(),
                model: None,
                metric_value: Some(groups.len() as f64),
                baseline_value: Some(total_sessions as f64),
                sample_size: groups.len() as i64,
                eligible_population: total_sessions,
                coverage: Some((groups.len() as f64 / total_sessions.max(1) as f64).clamp(0.0, 1.0)),
                evidence,
                breakdown: Vec::new(),
                limitations: vec![
                    "Repeated identical tool calls may be intentional retries, polling or verification; this is not classified as waste.".to_string(),
                    "Stored tool arguments may be truncated or normalized by source adapters.".to_string(),
                ],
                composition_effect: false,
                confidence_rationale: "Requires at least 3 identical tool_use payloads within a session and the minimum session count in scope.".to_string(),
                suggested_action: "Inspect repeated calls for loops, polling, or missing caching.".to_string(),
                verification_method: "Group tool_use events by session_id, tool_name, and stored content within the selected UTC date range and scope.".to_string(),
            });
        }
    }

    // 10. Sessions with repeated correction signals.
    {
        let clause = session_scope_clause("s");
        let sql = format!(
            "SELECT s.id, s.correction_signals FROM sessions s
             WHERE s.correction_signals >= 2 AND {clause}
             ORDER BY s.correction_signals DESC, s.id ASC LIMIT 5"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(named_params! {
            ":from": ctx.from.as_deref(),
            ":to": ctx.to.as_deref(),
            ":project": ctx.project_id,
            ":source": ctx.source.as_deref(),
        })?;
        let mut flagged: Vec<(String, i64)> = Vec::new();
        while let Some(r) = rows.next()? {
            flagged.push((r.get(0)?, r.get(1)?));
        }
        let (total_sessions, _, total_corr, _, _) = period_session_stats(conn, &ctx)?;
        if !flagged.is_empty() && total_sessions >= min_period_sessions && total_corr > 0 {
            let avg = total_corr as f64 / total_sessions as f64;
            let evidence: Vec<EvidenceRef> = flagged
                .iter()
                .map(|(sid, count)| {
                    EvidenceRef::session(
                        sid.clone(),
                        Some(format!("{} recorded correction signals", count)),
                    )
                })
                .collect();
            drafts.push(DraftFinding {
                insight_type: "repeated_correction_signals",
                category: "Activity",
                title: format!("{} sessions have repeated correction signals", flagged.len()),
                summary: format!(
                    "At least {} sessions in scope recorded 2 or more correction signals; the scope average is {:.2} per session. Correction signals are heuristic language cues, not verified failures.",
                    flagged.len(),
                    avg
                ),
                classification: "inferred",
                is_global: false,
                project_id: ctx.project_id,
                source: ctx.source.clone(),
                model: None,
                metric_value: Some(flagged.len() as f64),
                baseline_value: Some(avg),
                sample_size: flagged.len() as i64,
                eligible_population: total_sessions,
                coverage: Some((flagged.len() as f64 / total_sessions.max(1) as f64).clamp(0.0, 1.0)),
                evidence,
                breakdown: Vec::new(),
                limitations: vec![
                    "Correction signals are heuristic language cues and may include duplicated, system-injected or continuation messages.".to_string(),
                    "Not validated as genuine task corrections; do not treat as failure counts.".to_string(),
                ],
                composition_effect: false,
                confidence_rationale: "Requires at least the minimum session count in scope and sessions with 2+ recorded correction signals.".to_string(),
                suggested_action: "Inspect these sessions to understand where clarification was needed, and check message provenance.".to_string(),
                verification_method: "Count sessions.correction_signals within the selected UTC date range and scope.".to_string(),
            });
        }
    }

    // 11. High estimated-cost sessions with limited outcome evidence.
    {
        let clause = session_scope_clause("s");
        let sql = format!(
            "SELECT s.id, s.estimated_cost_usd, s.correction_signals, s.error_signals
             FROM sessions s WHERE {clause}"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(named_params! {
            ":from": ctx.from.as_deref(),
            ":to": ctx.to.as_deref(),
            ":project": ctx.project_id,
            ":source": ctx.source.as_deref(),
        })?;
        let mut all: Vec<(String, f64, i64, i64)> = Vec::new();
        while let Some(r) = rows.next()? {
            all.push((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?));
        }
        let costs: Vec<f64> = all.iter().map(|s| s.1).collect();
        let with_cost: Vec<_> = all.iter().filter(|s| s.1 > 0.0).collect();
        let min_cost_sessions = if ctx.is_filtered() { 5 } else { 20 };
        if with_cost.len() >= min_cost_sessions {
            let p90 = percentile(&costs, 0.9);
            let med = median(&costs);
            let flagged: Vec<_> = with_cost
                .iter()
                .filter(|s| s.1 >= p90 && s.2 == 0 && s.3 == 0)
                .collect();
            if !flagged.is_empty() {
                let evidence: Vec<EvidenceRef> = flagged
                    .iter()
                    .take(5)
                    .map(|s| {
                        EvidenceRef::session(
                            s.0.clone(),
                            Some(format!(
                                "estimated list-price cost ${:.2}; no recorded correction or error signals",
                                s.1
                            )),
                        )
                    })
                    .collect();
                drafts.push(DraftFinding {
                    insight_type: "high_cost_limited_outcome_evidence",
                    category: "Efficiency",
                    title: format!("{} high-cost sessions have limited outcome evidence", flagged.len()),
                    summary: format!(
                        "{} sessions at or above the 90th percentile of estimated list-price cost (${:.2}) in scope recorded no correction or error signals. Missing signals are not proof of success or failure, and estimated cost is not a bill.",
                        flagged.len(),
                        p90
                    ),
                    classification: "observed",
                    is_global: false,
                    project_id: ctx.project_id,
                    source: ctx.source.clone(),
                    model: None,
                    metric_value: Some(flagged.len() as f64),
                    baseline_value: Some(med),
                    sample_size: flagged.len() as i64,
                    eligible_population: with_cost.len() as i64,
                    coverage: Some((flagged.len() as f64 / with_cost.len() as f64).clamp(0.0, 1.0)),
                    evidence,
                    breakdown: Vec::new(),
                    limitations: vec![
                        "Estimated cost is modeled from a static API-equivalent price table and is not actual billing.".to_string(),
                        "Missing correction/error signals do not prove success or absence of failure.".to_string(),
                    ],
                    composition_effect: false,
                    confidence_rationale: format!("Requires at least {} sessions with non-zero estimated cost in scope.", min_cost_sessions),
                    suggested_action: "Inspect these sessions and consider adding explicit outcome verification.".to_string(),
                    verification_method: "Compare estimated_cost_usd against the scope 90th percentile and check recorded correction/error signals.".to_string(),
                });
            }
        }
    }

    // 12. Sources with incomplete token telemetry.
    if ctx.project_id.is_none() {
        let mut incomplete: Vec<(String, i64, i64, f64, i64)> = Vec::new();
        let mut source_names = sources_in_scope(conn, &ctx)?;
        if let Some(ref s) = ctx.source {
            source_names.retain(|n| n == s);
        }
        let mut total_scoped = 0i64;
        for source in &source_names {
            let (sessions, zero_tokens, unknown_models): (i64, i64, i64) = conn.query_row(
                "SELECT COUNT(*),
                        COALESCE(SUM(CASE WHEN (s.input_tokens + s.output_tokens + s.cache_read_tokens + s.cache_write_tokens) = 0 THEN 1 ELSE 0 END),0),
                        COALESCE(SUM(CASE WHEN (s.primary_model IS NULL OR s.primary_model = '' OR s.primary_model = 'unknown' OR s.primary_model = '<synthetic>') THEN 1 ELSE 0 END),0)
                 FROM sessions s
                 WHERE s.source_name = :source
                   AND (:from IS NULL OR substr(s.started_at,1,10) >= :from)
                   AND (:to IS NULL OR substr(s.started_at,1,10) <= :to)
                   AND s.started_at IS NOT NULL AND s.started_at != ''",
                named_params! {
                    ":source": source,
                    ":from": ctx.from.as_deref(),
                    ":to": ctx.to.as_deref(),
                },
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?;
            total_scoped += sessions;
            if sessions >= 5 {
                let ratio = zero_tokens as f64 / sessions as f64;
                if ratio >= 0.5 || unknown_models > 0 {
                    incomplete.push((source.clone(), zero_tokens, sessions, ratio, unknown_models));
                }
            }
        }
        if !incomplete.is_empty() {
            incomplete.sort_by(|a, b| b.3.partial_cmp(&a.3).unwrap_or(std::cmp::Ordering::Equal));
            let evidence: Vec<EvidenceRef> = incomplete
                .iter()
                .take(5)
                .map(|(name, missing, total, _, _)| {
                    EvidenceRef::source(
                        name.clone(),
                        Some(format!(
                            "{} of {} sessions have zero recorded tokens",
                            missing, total
                        )),
                    )
                })
                .collect();
            let top = &incomplete[0];
            drafts.push(DraftFinding {
                insight_type: "incomplete_source_telemetry",
                category: "Data quality",
                title: format!("{} sources have incomplete token telemetry", incomplete.len()),
                summary: format!(
                    "{} of {} sessions in {} have zero recorded tokens within scope. Missing telemetry is distinct from verified zero usage.",
                    top.1, top.2, crate::discovery::display_name_for(&top.0)
                ),
                classification: "observed",
                is_global: ctx.source.is_none(),
                project_id: None,
                source: Some(top.0.clone()),
                model: None,
                metric_value: Some(top.3 * 100.0),
                baseline_value: Some(0.0),
                sample_size: top.2,
                eligible_population: total_scoped,
                coverage: Some((1.0 - top.3).clamp(0.0, 1.0)),
                evidence,
                breakdown: incomplete
                    .iter()
                    .map(|(name, missing, total, ratio, unknown)| InsightBreakdownRow {
                        key: name.clone(),
                        label: crate::discovery::display_name_for(name),
                        current: *ratio * 100.0,
                        previous: None,
                        change_percent: None,
                        sample_size: *total,
                        previous_sample_size: None,
                        coverage: Some((1.0 - ratio).clamp(0.0, 1.0)),
                        note: Some(format!("{} zero-token sessions; {} unknown-model sessions", missing, unknown)),
                    })
                    .collect(),
                limitations: vec![
                    "Missing telemetry is distinct from verified zero usage.".to_string(),
                    "Counts are scoped to the selected date range; project filters are not supported for source-level telemetry findings.".to_string(),
                ],
                composition_effect: false,
                confidence_rationale: "Uses per-source session counts and zero-token session counts within the selected date range and scope.".to_string(),
                suggested_action: "Review source adapter coverage in the Sources data-quality section.".to_string(),
                verification_method: "Count sessions with zero recorded tokens per source within the selected UTC date range.".to_string(),
            });
        }
    }

    // Add P1 deterministic workflow/context findings into Insights as well so they
    // are visible alongside analytical findings without duplicating the Opportunities workspace.
    // (Opportunities workspace exposes the full evidence-linked candidate lists.)

    Ok(drafts)
}

pub fn get_insights(
    conn: &Connection,
    range: &DateRange,
    filter: &InsightFilter,
) -> Result<Vec<InsightFinding>> {
    ensure_cache_tables(conn)?;
    let today = Utc::now().date_naive();
    let logical_scope = logical_scope_key(range, filter);
    let fingerprint = data_fingerprint(conn)?;
    let cache_key = format!(
        "{}|analysis={}|fingerprint={}",
        logical_scope, ANALYSIS_VERSION, fingerprint
    );
    let generated_at = Utc::now().to_rfc3339();
    let mut findings = match load_cached_findings(conn, &cache_key)? {
        Some(v) => v,
        None => {
            let drafts = compute_drafts(conn, range, filter, today)?;
            let ctx = ScopeCtx::from_range_filter(range, filter);
            let (current_range, previous_range) = effective_comparison_range(range, today);
            let comparison_types = [
                "tool_calls_per_session_change",
                "tokens_per_session_change",
                "errors_per_tool_call_change",
                "session_activity_change",
                "model_usage_share_change",
                "multi_model_session_growth",
                "source_usage_share_change",
            ];
            let mut built = Vec::new();
            for (idx, d) in drafts.iter().take(60).enumerate() {
                let comp = if comparison_types.contains(&d.insight_type) {
                    Some((&current_range, &previous_range))
                } else {
                    None
                };
                built.push(make_finding(
                    idx as i64 + 1,
                    d,
                    &ctx,
                    range,
                    comp,
                    &generated_at,
                ));
            }
            // Persist and reload to assign stable database IDs.
            persist_scope_findings(
                conn,
                &logical_scope,
                &cache_key,
                &fingerprint,
                &built,
                &generated_at,
            )?;
            load_cached_findings(conn, &cache_key)?.unwrap_or_default()
        }
    };

    let category_filter = filter
        .category
        .as_deref()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty() && s != "all");
    if let Some(ref cat) = category_filter {
        findings.retain(|f| f.category.to_lowercase() == *cat);
    }
    Ok(findings)
}

// ---------------------------------------------------------------------------
// Evidence navigation APIs
// ---------------------------------------------------------------------------

pub fn get_insight_detail(conn: &Connection, id: i64) -> Result<Option<InsightFinding>> {
    ensure_cache_tables_safe(conn)?;
    let payload: Option<String> = conn
        .query_row(
            "SELECT payload_json FROM insight_finding_payloads WHERE finding_id = ?1",
            params![id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(payload) = payload else {
        return Ok(None);
    };
    let mut finding: InsightFinding = serde_json::from_str(&payload)?;
    finding.id = id;
    Ok(Some(finding))
}

fn ensure_cache_tables_safe(conn: &Connection) -> Result<()> {
    ensure_cache_tables(conn)
}

#[derive(Debug, Clone, Serialize)]
pub struct InsightSessionItem {
    pub id: String,
    pub source_name: String,
    pub project_name: Option<String>,
    pub title: Option<String>,
    pub primary_model: Option<String>,
    pub started_at: Option<String>,
    pub tool_call_count: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub estimated_cost_usd: f64,
    pub correction_signals: i64,
    pub error_signals: i64,
    pub note: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct InsightSessionList {
    pub finding_id: i64,
    pub kind: String,
    pub from: Option<String>,
    pub to: Option<String>,
    pub comparison_from: Option<String>,
    pub comparison_to: Option<String>,
    pub total: i64,
    pub offset: i64,
    pub limit: i64,
    pub has_more: bool,
    pub sessions: Vec<InsightSessionItem>,
}

fn fetch_session_item(conn: &Connection, id: &str) -> Result<Option<InsightSessionItem>> {
    conn.query_row(
        "SELECT s.id, s.source_name, p.name, s.title, s.primary_model, s.started_at,
                s.tool_call_count, s.input_tokens, s.output_tokens, s.cache_read_tokens,
                s.cache_write_tokens, s.estimated_cost_usd, s.correction_signals, s.error_signals
         FROM sessions s LEFT JOIN projects p ON p.id = s.project_id
         WHERE s.id = ?1",
        params![id],
        |r| {
            Ok(InsightSessionItem {
                id: r.get(0)?,
                source_name: r.get(1)?,
                project_name: r.get(2)?,
                title: r.get(3)?,
                primary_model: r.get(4)?,
                started_at: r.get(5)?,
                tool_call_count: r.get(6)?,
                input_tokens: r.get(7)?,
                output_tokens: r.get(8)?,
                cache_read_tokens: r.get(9)?,
                cache_write_tokens: r.get(10)?,
                estimated_cost_usd: r.get(11)?,
                correction_signals: r.get(12)?,
                error_signals: r.get(13)?,
                note: None,
            })
        },
    )
    .optional()
    .map_err(Into::into)
}

pub fn get_insight_sessions(
    conn: &Connection,
    finding_id: i64,
    kind: &str,
    from_override: Option<&str>,
    to_override: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<Option<InsightSessionList>> {
    let Some(finding) = get_insight_detail(conn, finding_id)? else {
        return Ok(None);
    };
    let limit = limit.clamp(1, 200);
    let offset = offset.max(0);
    let kind = match kind.trim().to_lowercase().as_str() {
        "eligible" => "eligible",
        "comparison" => "comparison",
        "examples" => "examples",
        _ => "supporting",
    };
    let (default_from, default_to) = match kind {
        "comparison" => {
            if finding.comparison_from.is_some() || finding.comparison_to.is_some() {
                (
                    finding.comparison_from.clone(),
                    finding.comparison_to.clone(),
                )
            } else if finding.period_start.is_some() && finding.period_end.is_some() {
                let period = DateRange::from_strs(
                    finding.period_start.as_deref(),
                    finding.period_end.as_deref(),
                );
                let prev = period.previous_equivalent();
                (prev.from, prev.to)
            } else {
                (None, None)
            }
        }
        _ => (finding.period_start.clone(), finding.period_end.clone()),
    };
    let from = from_override
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or(default_from);
    let to = to_override
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or(default_to);
    if kind == "comparison" && from.is_none() && to.is_none() {
        return Ok(Some(InsightSessionList {
            finding_id,
            kind: kind.to_string(),
            from: None,
            to: None,
            comparison_from: finding.comparison_from.clone(),
            comparison_to: finding.comparison_to.clone(),
            total: 0,
            offset,
            limit,
            has_more: false,
            sessions: Vec::new(),
        }));
    }

    let mut sessions: Vec<InsightSessionItem> = Vec::new();
    if kind == "supporting" || kind == "examples" {
        let mut seen = HashSet::new();
        for ev in &finding.evidence {
            if let Some(ref sid) = ev.session_id {
                if !seen.insert(sid.clone()) {
                    continue;
                }
                if let Some(mut item) = fetch_session_item(conn, sid)? {
                    if let Some(ref f) = from {
                        if item
                            .started_at
                            .as_deref()
                            .map(|d| &d[..d.len().min(10)] < f.as_str())
                            .unwrap_or(true)
                        {
                            continue;
                        }
                    }
                    if let Some(ref t) = to {
                        if item
                            .started_at
                            .as_deref()
                            .map(|d| &d[..d.len().min(10)] > t.as_str())
                            .unwrap_or(true)
                        {
                            continue;
                        }
                    }
                    item.note = ev.note.clone();
                    sessions.push(item);
                }
            }
        }
        if kind == "examples" && sessions.is_empty() {
            // Fall back to a small sample of the eligible scope.
            let fallback = get_insight_sessions(
                conn,
                finding_id,
                "eligible",
                from.as_deref(),
                to.as_deref(),
                limit,
                0,
            )?;
            if let Some(mut list) = fallback {
                list.kind = "examples".to_string();
                return Ok(Some(list));
            }
        }
        let total = sessions.len() as i64;
        let start = offset as usize;
        let end = (start + limit as usize).min(sessions.len());
        let page = if start < sessions.len() {
            sessions[start..end].to_vec()
        } else {
            Vec::new()
        };
        let has_more = end < sessions.len();
        return Ok(Some(InsightSessionList {
            finding_id,
            kind: kind.to_string(),
            from,
            to,
            comparison_from: finding.comparison_from.clone(),
            comparison_to: finding.comparison_to.clone(),
            total,
            offset,
            limit,
            has_more,
            sessions: page,
        }));
    }

    let conditions = format!(
        "s.started_at IS NOT NULL AND s.started_at != '' \
         AND {project_clause} \
         AND (:source IS NULL OR s.source_name = :source) \
         AND (:from IS NULL OR substr(s.started_at,1,10) >= :from) \
         AND (:to IS NULL OR substr(s.started_at,1,10) <= :to)",
        project_clause = project_scope_sql("s")
    );
    let total: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM sessions s WHERE {conditions}"),
        named_params! {
            ":project": finding.scope_project_id,
            ":source": finding.scope_source.as_deref(),
            ":from": from.as_deref(),
            ":to": to.as_deref(),
        },
        |r| r.get(0),
    )?;
    let sql = format!(
        "SELECT s.id, s.source_name, p.name, s.title, s.primary_model, s.started_at,
                s.tool_call_count, s.input_tokens, s.output_tokens, s.cache_read_tokens,
                s.cache_write_tokens, s.estimated_cost_usd, s.correction_signals, s.error_signals
         FROM sessions s LEFT JOIN projects p ON p.id = s.project_id
         WHERE {conditions}
         ORDER BY s.started_at DESC, s.id ASC
         LIMIT :limit OFFSET :offset"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            named_params! {
                ":project": finding.scope_project_id,
                ":source": finding.scope_source.as_deref(),
                ":from": from.as_deref(),
                ":to": to.as_deref(),
                ":limit": limit,
                ":offset": offset,
            },
            |r| {
                Ok(InsightSessionItem {
                    id: r.get(0)?,
                    source_name: r.get(1)?,
                    project_name: r.get(2)?,
                    title: r.get(3)?,
                    primary_model: r.get(4)?,
                    started_at: r.get(5)?,
                    tool_call_count: r.get(6)?,
                    input_tokens: r.get(7)?,
                    output_tokens: r.get(8)?,
                    cache_read_tokens: r.get(9)?,
                    cache_write_tokens: r.get(10)?,
                    estimated_cost_usd: r.get(11)?,
                    correction_signals: r.get(12)?,
                    error_signals: r.get(13)?,
                    note: None,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let has_more = offset + (rows.len() as i64) < total;
    Ok(Some(InsightSessionList {
        finding_id,
        kind: kind.to_string(),
        from,
        to,
        comparison_from: finding.comparison_from.clone(),
        comparison_to: finding.comparison_to.clone(),
        total,
        offset,
        limit,
        has_more,
        sessions: rows,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::memory_db;

    fn seed_scoped_fixture(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO projects (id,name,root_path,created_at,updated_at) VALUES
                (1,'main','/tmp/synthetic/main','2026-01-01','2026-01-01'),
                (2,'small-a','/tmp/synthetic/a','2026-01-01','2026-01-01'),
                (3,'small-b','/tmp/synthetic/b','2026-01-01','2026-01-01');
             INSERT INTO sources (name,root_path,detected,last_scanned_at) VALUES
                ('claude_code','/tmp/synthetic/claude',1,'2026-06-01T00:00:00Z'),
                ('gemini_cli','/tmp/synthetic/gemini',1,'2026-06-01T00:00:00Z');
             INSERT INTO sessions (id,source_name,project_id,title,primary_model,started_at,tool_call_count,correction_signals,error_signals,input_tokens,output_tokens,estimated_cost_usd)
                VALUES ('small1','gemini_cli',3,'Small','gemini-2.5-pro','2026-06-01T10:00:00Z',1,0,0,10,2,0.0);
             INSERT INTO model_usage (session_id,model,day,input_tokens,output_tokens,turns,estimated_cost_usd)
                VALUES ('small1','gemini-2.5-pro','2026-06-01',10,2,1,0.0);
             INSERT INTO events (session_id,seq,timestamp,role,event_type,tool_name,content) VALUES ('small1',1,'2026-06-01T10:00:00Z','assistant','tool_use','Read','{}');
             INSERT INTO events (session_id,seq,timestamp,role,event_type,tool_name,content) VALUES ('small1',2,'2026-06-01T10:00:00Z','tool','tool_result','Read','ok');",
        )
        .unwrap();
        // 20 claude sessions in project 1, 20 gemini sessions in project 2.
        for i in 1..=20 {
            let day = format!("2026-06-{:02}T10:00:00Z", i);
            conn.execute(
                "INSERT INTO sessions (id,source_name,project_id,title,primary_model,started_at,tool_call_count,correction_signals,error_signals,input_tokens,output_tokens,estimated_cost_usd)
                 VALUES (?1,'claude_code',1,?2,'claude-opus-5-5',?3,3,?4,0,100,20,0.01)",
                params![format!("s{i}"), format!("Session {i}"), day, if i == 1 { 3 } else { 0 }],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO model_usage (session_id,model,day,input_tokens,output_tokens,turns,estimated_cost_usd)
                 VALUES (?1,'claude-opus-5-5',?2,100,20,1,0.01)",
                params![format!("s{i}"), &day[..10]],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sessions (id,source_name,project_id,title,primary_model,started_at,tool_call_count,correction_signals,error_signals,input_tokens,output_tokens,estimated_cost_usd)
                 VALUES (?1,'gemini_cli',2,?2,'gemini-2.5-pro',?3,1,0,0,50,10,0.0)",
                params![format!("g{i}"), format!("Gemini {i}"), day],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO model_usage (session_id,model,day,input_tokens,output_tokens,turns,estimated_cost_usd)
                 VALUES (?1,'gemini-2.5-pro',?2,50,10,1,0.0)",
                params![format!("g{i}"), &day[..10]],
            )
            .unwrap();
            // tool use/result pairs for comparable coverage
            conn.execute(
                "INSERT INTO events (session_id,seq,timestamp,role,event_type,tool_name,content) VALUES (?1,1,?2,'assistant','tool_use','Bash','{}')",
                params![format!("s{i}"), day],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO events (session_id,seq,timestamp,role,event_type,tool_name,content) VALUES (?1,2,?2,'tool','tool_result','Bash','ok')",
                params![format!("s{i}"), day],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO events (session_id,seq,timestamp,role,event_type,tool_name,content) VALUES (?1,1,?2,'assistant','tool_use','Read','{}')",
                params![format!("g{i}"), day],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO events (session_id,seq,timestamp,role,event_type,tool_name,content) VALUES (?1,2,?2,'tool','tool_result','Read','ok')",
                params![format!("g{i}"), day],
            )
            .unwrap();
        }
        for i in 0..25 {
            let is_err = if i < 6 { 1 } else { 0 };
            conn.execute(
                "INSERT INTO tool_calls (session_id,event_seq,tool_name,is_error,timestamp)
                 VALUES ('s1',?1,'Bash',?2,'2026-06-01T10:00:00Z')",
                params![100 + i, is_err],
            )
            .unwrap();
        }
    }

    #[test]
    fn deterministic_insights_are_cached_and_scoped() {
        let conn = memory_db();
        seed_scoped_fixture(&conn);
        let range = DateRange::from_strs(Some("2026-06-01"), Some("2026-06-30"));
        let filter = InsightFilter::default();
        let first = get_insights(&conn, &range, &filter).unwrap();
        let second = get_insights(&conn, &range, &filter).unwrap();
        assert!(!first.is_empty());
        assert_eq!(first.len(), second.len());
        assert!(first
            .iter()
            .any(|f| f.insight_type == "token_concentration"));
        assert!(first
            .iter()
            .any(|f| f.insight_type == "recurring_tool_errors"));
        assert!(first
            .iter()
            .any(|f| f.insight_type == "repeated_correction_signals"));
        assert!(first.iter().all(|f| f.classification != "observation"));
        let stored: i64 = conn
            .query_row("SELECT COUNT(*) FROM insight_findings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, first.len() as i64);

        // Cache hit should not rewrite rows.
        let ids_before: Vec<i64> = first.iter().map(|f| f.id).collect();
        let third = get_insights(&conn, &range, &filter).unwrap();
        let ids_after: Vec<i64> = third.iter().map(|f| f.id).collect();
        assert_eq!(ids_before, ids_after);

        // Project-scoped calculation changes populations and excludes global findings.
        let project_filter = InsightFilter {
            project_id: Some(1),
            ..InsightFilter::default()
        };
        let project_findings = get_insights(&conn, &range, &project_filter).unwrap();
        assert!(project_findings
            .iter()
            .all(|f| f.scope_project_id == Some(1)));
        assert!(project_findings
            .iter()
            .all(|f| f.insight_type != "source_usage_share_change"));

        // Source-scoped calculation.
        let source_filter = InsightFilter {
            source: Some("gemini_cli".to_string()),
            ..InsightFilter::default()
        };
        let source_findings = get_insights(&conn, &range, &source_filter).unwrap();
        assert!(source_findings
            .iter()
            .all(|f| f.scope_source.as_deref() == Some("gemini_cli")));
        assert!(source_findings
            .iter()
            .all(|f| f.insight_type != "source_usage_share_change"));

        // Invalidation after association change: cache key changes and findings are recomputed.
        let logical = logical_scope_key(&range, &filter);
        let key_before: String = conn
            .query_row(
                "SELECT cache_key FROM insight_cache_entries WHERE logical_scope = ?1",
                params![logical],
                |r| r.get(0),
            )
            .unwrap();
        conn.execute("UPDATE sessions SET project_id = 3 WHERE id = 's1'", [])
            .unwrap();
        let after = get_insights(&conn, &range, &filter).unwrap();
        assert!(!after.is_empty());
        let key_after: String = conn
            .query_row(
                "SELECT cache_key FROM insight_cache_entries WHERE logical_scope = ?1",
                params![logical],
                |r| r.get(0),
            )
            .unwrap();
        assert_ne!(key_before, key_after);
        let same_scope_entries: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM insight_cache_entries WHERE logical_scope = ?1",
                params![logical],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(same_scope_entries, 1);
    }

    #[test]
    fn source_stratified_comparison_detects_composition_effect_and_scopes_sources() {
        let conn = memory_db();
        conn.execute_batch(
            "INSERT INTO sources (name,root_path,detected,last_scanned_at) VALUES
                ('claude_code','/tmp/synthetic/claude',1,'2026-06-01T00:00:00Z'),
                ('gemini_cli','/tmp/synthetic/gemini',1,'2026-06-01T00:00:00Z');",
        )
        .unwrap();
        for i in 1..=20 {
            let may = format!("2026-05-{:02}T10:00:00Z", i);
            let jun = format!("2026-06-{:02}T10:00:00Z", i);
            conn.execute(
                "INSERT INTO sessions (id,source_name,title,primary_model,started_at,tool_call_count) VALUES (?1,'claude_code','C','claude-opus-5-5',?2,10)",
                params![format!("cm{i}"), may],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sessions (id,source_name,title,primary_model,started_at,tool_call_count) VALUES (?1,'claude_code','C','claude-opus-5-5',?2,6)",
                params![format!("cj{i}"), jun],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sessions (id,source_name,title,primary_model,started_at,tool_call_count) VALUES (?1,'gemini_cli','G','gemini-2.5-pro',?2,1)",
                params![format!("gm{i}"), may],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sessions (id,source_name,title,primary_model,started_at,tool_call_count) VALUES (?1,'gemini_cli','G','gemini-2.5-pro',?2,20)",
                params![format!("gj{i}"), jun],
            )
            .unwrap();
            for (sid, day) in [
                (format!("cm{i}"), &may),
                (format!("cj{i}"), &jun),
                (format!("gm{i}"), &may),
                (format!("gj{i}"), &jun),
            ] {
                conn.execute(
                    "INSERT INTO events (session_id,seq,timestamp,role,event_type,tool_name,content) VALUES (?1,1,?2,'assistant','tool_use','Bash','{}')",
                    params![sid, day],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO events (session_id,seq,timestamp,role,event_type,tool_name,content) VALUES (?1,2,?2,'tool','tool_result','Bash','ok')",
                    params![sid, day],
                )
                .unwrap();
            }
        }
        let range = DateRange::from_strs(Some("2026-06-01"), Some("2026-06-30"));
        let findings = get_insights(&conn, &range, &InsightFilter::default()).unwrap();
        let tool_finding = findings
            .iter()
            .find(|f| f.insight_type == "tool_calls_per_session_change")
            .expect("tool calls comparison finding");
        assert!(tool_finding.composition_effect);
        assert!(tool_finding.metric_value.unwrap() > tool_finding.baseline_value.unwrap());
        let claude = tool_finding
            .breakdown
            .iter()
            .find(|r| r.key == "claude_code")
            .expect("claude stratum");
        let gemini = tool_finding
            .breakdown
            .iter()
            .find(|r| r.key == "gemini_cli")
            .expect("gemini stratum");
        assert!(claude.change_percent.unwrap() < 0.0);
        assert!(gemini.change_percent.unwrap() > 0.0);

        let scoped = get_insights(
            &conn,
            &range,
            &InsightFilter {
                source: Some("claude_code".to_string()),
                ..InsightFilter::default()
            },
        )
        .unwrap();
        let scoped_tool = scoped
            .iter()
            .find(|f| f.insight_type == "tool_calls_per_session_change")
            .expect("source scoped tool calls finding");
        assert!(!scoped_tool.composition_effect);
        assert_eq!(scoped_tool.breakdown.len(), 1);
        assert!(scoped_tool.metric_value.unwrap() < scoped_tool.baseline_value.unwrap());
        assert_eq!(scoped_tool.sample_size, 20);
    }

    #[test]
    fn suppresses_cross_source_error_comparison_when_coverage_is_incomparable() {
        let conn = memory_db();
        conn.execute_batch(
            "INSERT INTO sources (name,root_path,detected,last_scanned_at) VALUES
                ('claude_code','/tmp/synthetic/claude',1,'2026-06-01T00:00:00Z'),
                ('antigravity','/tmp/synthetic/anti',1,'2026-06-01T00:00:00Z');",
        )
        .unwrap();
        for i in 1..=20 {
            let day = format!("2026-06-{:02}T10:00:00Z", i);
            conn.execute(
                "INSERT INTO sessions (id,source_name,title,primary_model,started_at,tool_call_count) VALUES (?1,'claude_code','C','claude-opus-5-5',?2,5)",
                params![format!("c{i}"), day],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO sessions (id,source_name,title,primary_model,started_at,tool_call_count) VALUES (?1,'antigravity','A','unknown',?2,5)",
                params![format!("a{i}"), day],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO events (session_id,seq,timestamp,role,event_type,tool_name,content) VALUES (?1,1,?2,'assistant','tool_use','Bash','{}')",
                params![format!("c{i}"), day],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO events (session_id,seq,timestamp,role,event_type,tool_name,content) VALUES (?1,2,?2,'tool','tool_result','Bash','ok')",
                params![format!("c{i}"), day],
            )
            .unwrap();
            // antigravity has tool uses but no recorded tool results -> 0% coverage
            conn.execute(
                "INSERT INTO events (session_id,seq,timestamp,role,event_type,tool_name,content) VALUES (?1,1,?2,'assistant','tool_use','Bash','{}')",
                params![format!("a{i}"), day],
            )
            .unwrap();
        }
        for i in 0..25 {
            let is_err = if i < 6 { 1 } else { 0 };
            conn.execute(
                "INSERT INTO tool_calls (session_id,event_seq,tool_name,is_error,timestamp) VALUES ('c1',?1,'Bash',?2,'2026-06-01T10:00:00Z')",
                params![100 + i, is_err],
            )
            .unwrap();
        }
        let range = DateRange::from_strs(Some("2026-06-01"), Some("2026-06-30"));
        let findings = get_insights(&conn, &range, &InsightFilter::default()).unwrap();
        assert!(!findings
            .iter()
            .any(|f| f.insight_type == "recurring_tool_errors"));
        assert!(!findings
            .iter()
            .any(|f| f.insight_type == "tool_calls_per_session_change"));
        // Source-filtered single-source view is still calculable.
        let scoped = get_insights(
            &conn,
            &range,
            &InsightFilter {
                source: Some("claude_code".to_string()),
                ..InsightFilter::default()
            },
        )
        .unwrap();
        assert!(scoped
            .iter()
            .any(|f| f.insight_type == "recurring_tool_errors"));
    }

    #[test]
    fn detects_composition_effect() {
        let (effect, notes) = detect_composition_effect(
            57.0,
            &[
                ("claude_code".to_string(), -24.5, 500),
                ("antigravity".to_string(), -1.0, 200),
            ],
        );
        assert!(effect);
        assert!(!notes.is_empty());
    }

    #[test]
    fn evidence_detail_and_session_lists_support_date_filters() {
        let conn = memory_db();
        seed_scoped_fixture(&conn);
        let range = DateRange::from_strs(Some("2026-06-01"), Some("2026-06-30"));
        let findings = get_insights(&conn, &range, &InsightFilter::default()).unwrap();
        let finding = findings
            .iter()
            .find(|f| f.insight_type == "recurring_tool_errors")
            .unwrap();
        let detail = get_insight_detail(&conn, finding.id).unwrap().unwrap();
        assert_eq!(detail.id, finding.id);
        let supporting = get_insight_sessions(&conn, finding.id, "supporting", None, None, 50, 0)
            .unwrap()
            .unwrap();
        assert!(supporting.sessions.iter().all(|s| s.id == "s1"));
        let eligible = get_insight_sessions(
            &conn,
            finding.id,
            "eligible",
            Some("2026-06-01"),
            Some("2026-06-05"),
            50,
            0,
        )
        .unwrap()
        .unwrap();
        assert_eq!(eligible.total, 11);
    }
}
