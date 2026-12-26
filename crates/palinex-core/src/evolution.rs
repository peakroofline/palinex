use anyhow::Result;
use chrono::{Datelike, Duration, NaiveDate, Utc};
use rusqlite::{params, Connection};
use serde::Serialize;
use std::collections::{BTreeSet, HashMap, HashSet};

use crate::analytics::model_family;
use crate::date_range::DateRange;
use crate::discovery::display_name_for;

pub const RETURNING_GAP_DAYS: i64 = 60;

/// Human-readable label for a model family key.
fn family_display_name(family: &str) -> &'static str {
    match family {
        "claude" => "Claude",
        "gemini" => "Gemini",
        "openai" => "OpenAI",
        "deepseek" => "DeepSeek",
        "open" => "Open models",
        _ => "Other",
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metric {
    Sessions,
    Tokens,
    TokensWithCache,
    Cost,
    ToolCalls,
    ActiveProjects,
    Corrections,
    Errors,
}

impl Metric {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.unwrap_or("tokens").trim().to_lowercase().as_str() {
            "sessions" | "session" => Self::Sessions,
            "tokens_with_cache" | "tokens_cache" | "tokens_incl_cache" => Self::TokensWithCache,
            "cost" | "estimated_cost" | "cost_usd" => Self::Cost,
            "tool_calls" | "tools" => Self::ToolCalls,
            "active_projects" | "projects" => Self::ActiveProjects,
            "corrections" | "correction_signals" => Self::Corrections,
            "errors" | "error_signals" => Self::Errors,
            _ => Self::Tokens,
        }
    }

    fn value(&self, b: &EvolutionBucket) -> f64 {
        match self {
            Self::Sessions => b.sessions as f64,
            Self::Tokens => b.tokens as f64,
            Self::TokensWithCache => (b.tokens + b.cache_tokens) as f64,
            Self::Cost => b.cost_usd,
            Self::ToolCalls => b.tool_calls as f64,
            Self::ActiveProjects => b.active_projects as f64,
            Self::Corrections => b.corrections as f64,
            Self::Errors => b.errors as f64,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Breakdown {
    None,
    Model,
    Family,
    Source,
    Project,
}

impl Breakdown {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.unwrap_or("none").trim().to_lowercase().as_str() {
            "model" | "models" => Self::Model,
            "family" | "families" | "provider" | "providers" => Self::Family,
            "source" | "agent" | "sources" => Self::Source,
            "project" | "projects" => Self::Project,
            _ => Self::None,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct EvolutionResponse {
    pub range_from: Option<String>,
    pub range_to: Option<String>,
    pub granularity: String,
    pub metric: String,
    pub breakdown: String,
    pub buckets: Vec<EvolutionBucket>,
    pub series: Vec<EvolutionSeries>,
    pub sources: Vec<SourceHistory>,
    pub models: Vec<ModelHistory>,
    pub model_transitions: Vec<ModelTransition>,
    pub multi_model_sessions: i64,
    pub projects: Vec<ProjectLifecycle>,
    pub returning_gap_days: i64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct EvolutionBucket {
    pub start: String,
    pub sessions: i64,
    pub tokens: i64,
    /// Cache reads and writes, kept apart from `tokens`.
    pub cache_tokens: i64,
    pub cost_usd: f64,
    pub tool_calls: i64,
    pub active_projects: i64,
    pub corrections: i64,
    pub errors: i64,
}

#[derive(Debug, Serialize)]
pub struct EvolutionSeries {
    pub key: String,
    pub label: String,
    pub values: Vec<f64>,
    pub total: f64,
}

#[derive(Debug, Serialize)]
pub struct SourceHistory {
    pub name: String,
    pub display_name: String,
    pub first_observed: Option<String>,
    pub last_observed: Option<String>,
    pub active_days: i64,
    pub active_months: i64,
    pub sessions: i64,
    pub tokens: i64,
    pub estimated_cost_usd: f64,
    pub recent_sessions: i64,
    pub recent_tokens: i64,
    pub recent_usage_share: f64,
    pub historical_usage_share: f64,
    pub has_recent_activity: bool,
}

#[derive(Debug, Serialize)]
pub struct ModelHistory {
    pub model: String,
    pub raw_model: String,
    pub model_family: String,
    pub first_observed: Option<String>,
    pub last_observed: Option<String>,
    pub sessions: i64,
    pub turns: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub tokens: i64,
    pub estimated_cost_usd: f64,
    pub token_share: f64,
    pub session_share: f64,
    pub cost_share: f64,
    pub monthly_usage: Vec<ModelMonthUsage>,
}

#[derive(Debug, Serialize)]
pub struct ModelMonthUsage {
    pub month: String,
    pub sessions: i64,
    pub tokens: i64,
    pub cost_usd: f64,
}

#[derive(Debug, Serialize)]
pub struct ModelTransition {
    pub from_model: String,
    pub to_model: String,
    pub count: i64,
}

#[derive(Debug, Serialize)]
pub struct ProjectLifecycle {
    pub id: i64,
    pub name: String,
    pub root_path: String,
    pub first_activity: Option<String>,
    pub last_activity: Option<String>,
    pub active_days: i64,
    pub sessions: i64,
    pub models: Vec<String>,
    pub total_tokens: i64,
    pub estimated_cost_usd: f64,
    pub tool_calls: i64,
    pub corrections: i64,
    pub errors: i64,
    pub days_since_last_activity: Option<i64>,
    pub returning: bool,
    pub longest_gap_days: i64,
}

fn parse_day(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(&s[..s.len().min(10)], "%Y-%m-%d").ok()
}

fn day_string(d: NaiveDate) -> String {
    d.format("%Y-%m-%d").to_string()
}

fn bucket_key(raw: &str, granularity: &str) -> Option<String> {
    if raw.len() < 10 {
        return None;
    }
    match granularity {
        "hour" => {
            if raw.len() >= 13 {
                Some(format!("{}:00:00", &raw[..13]))
            } else {
                parse_day(raw).map(|d| format!("{}T00:00:00", day_string(d)))
            }
        }
        "day" => parse_day(raw).map(day_string),
        "week" => parse_day(raw).map(|d| {
            let monday = d - Duration::days(d.weekday().num_days_from_monday() as i64);
            day_string(monday)
        }),
        "month" => parse_day(raw).map(|d| format!("{:04}-{:02}-01", d.year(), d.month())),
        _ => parse_day(raw).map(day_string),
    }
}

fn data_bounds(conn: &Connection) -> Result<(Option<String>, Option<String>)> {
    let mut min_day: Option<String> = None;
    let mut max_day: Option<String> = None;
    let mut merge = |lo: Option<String>, hi: Option<String>| {
        if let Some(lo) = lo {
            if min_day.as_ref().map(|m| lo < *m).unwrap_or(true) {
                min_day = Some(lo);
            }
        }
        if let Some(hi) = hi {
            if max_day.as_ref().map(|m| hi > *m).unwrap_or(true) {
                max_day = Some(hi);
            }
        }
    };
    let (lo, hi): (Option<String>, Option<String>) = conn.query_row(
        "SELECT MIN(substr(started_at,1,10)), MAX(substr(started_at,1,10)) FROM sessions
         WHERE started_at IS NOT NULL AND started_at >= '2020-01-01'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    merge(lo, hi);
    let (lo, hi): (Option<String>, Option<String>) = conn.query_row(
        "SELECT MIN(day), MAX(day) FROM model_usage WHERE day >= '2020-01-01'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    merge(lo, hi);
    let (lo, hi): (Option<String>, Option<String>) = conn.query_row(
        "SELECT MIN(timestamp), MAX(timestamp) FROM events
         WHERE timestamp IS NOT NULL AND timestamp >= '2020-01-01'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    merge(
        lo.map(|s| s.chars().take(10).collect()),
        hi.map(|s| s.chars().take(10).collect()),
    );
    let (lo, hi): (Option<String>, Option<String>) = conn.query_row(
        "SELECT MIN(timestamp), MAX(timestamp) FROM tool_calls
         WHERE timestamp IS NOT NULL AND timestamp >= '2020-01-01'",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    merge(
        lo.map(|s| s.chars().take(10).collect()),
        hi.map(|s| s.chars().take(10).collect()),
    );
    Ok((min_day, max_day))
}

fn resolve_granularity(
    requested: Option<&str>,
    range: &DateRange,
    min_day: Option<&str>,
    max_day: Option<&str>,
) -> String {
    if range.kind == "24h" {
        return "hour".to_string();
    }
    let from = range.from.as_deref().or(min_day);
    let to = range.to.as_deref().or(max_day);
    if let Some(req) = requested {
        let r = req.trim().to_lowercase();
        if matches!(r.as_str(), "hour" | "day" | "week" | "month") {
            if r == "hour" {
                if let (Some(f), Some(t)) = (from.and_then(parse_day), to.and_then(parse_day)) {
                    if (t - f).num_days() >= 2 {
                        return "day".to_string();
                    }
                } else {
                    return "day".to_string();
                }
            }
            return r;
        }
    }
    let (Some(f), Some(t)) = (from.and_then(parse_day), to.and_then(parse_day)) else {
        return "month".to_string();
    };
    if f == t && range.from.is_some() && range.to.is_some() {
        "hour".to_string()
    } else {
        let days = (t - f).num_days() + 1;
        if days <= 45 {
            "day".to_string()
        } else if days <= 180 {
            "week".to_string()
        } else {
            "month".to_string()
        }
    }
}

fn generate_buckets(start: NaiveDate, end: NaiveDate, granularity: &str) -> Vec<String> {
    let mut out = Vec::new();
    if start > end {
        return out;
    }
    match granularity {
        "hour" => {
            let mut d = start;
            while d <= end {
                for hour in 0..24 {
                    out.push(format!("{}T{:02}:00:00", day_string(d), hour));
                }
                d += Duration::days(1);
            }
        }
        "day" => {
            let mut d = start;
            while d <= end {
                out.push(day_string(d));
                d += Duration::days(1);
            }
        }
        "week" => {
            let mut d = start - Duration::days(start.weekday().num_days_from_monday() as i64);
            while d <= end {
                out.push(day_string(d));
                d += Duration::days(7);
            }
        }
        _ => {
            let mut d = NaiveDate::from_ymd_opt(start.year(), start.month(), 1).unwrap_or(start);
            while d <= end {
                out.push(format!("{:04}-{:02}-01", d.year(), d.month()));
                d = if d.month() == 12 {
                    NaiveDate::from_ymd_opt(d.year() + 1, 1, 1).unwrap_or(d)
                } else {
                    NaiveDate::from_ymd_opt(d.year(), d.month() + 1, 1).unwrap_or(d)
                };
            }
        }
    }
    out
}

pub fn get_evolution(
    conn: &Connection,
    range: &DateRange,
    metric_raw: Option<&str>,
    breakdown_raw: Option<&str>,
    granularity_raw: Option<&str>,
) -> Result<EvolutionResponse> {
    let metric = Metric::parse(metric_raw);
    let breakdown = Breakdown::parse(breakdown_raw);
    let today = Utc::now().date_naive();
    let (data_min, data_max) = data_bounds(conn)?;
    let granularity = resolve_granularity(
        granularity_raw,
        range,
        data_min.as_deref(),
        data_max.as_deref(),
    );
    let start_day = range
        .from
        .as_deref()
        .or(data_min.as_deref())
        .and_then(parse_day);
    let end_day = range
        .to
        .as_deref()
        .or(data_max.as_deref())
        .and_then(parse_day);

    let mut bucket_keys = match (start_day, end_day) {
        (Some(s), Some(e)) => generate_buckets(s, e, &granularity),
        _ => Vec::new(),
    };
    if range.kind == "24h" {
        let first = format!("{}:00:00", &crate::window::since()[..13]);
        let last = Utc::now().format("%Y-%m-%dT%H:00:00").to_string();
        bucket_keys.retain(|key| *key >= first && *key <= last);
    }
    let bucket_index: HashMap<String, usize> = bucket_keys
        .iter()
        .enumerate()
        .map(|(i, k)| (k.clone(), i))
        .collect();
    let mut buckets: Vec<EvolutionBucket> = bucket_keys
        .iter()
        .map(|start| EvolutionBucket {
            start: start.clone(),
            ..Default::default()
        })
        .collect();
    let mut project_sets: Vec<HashSet<i64>> = vec![HashSet::new(); buckets.len()];

    let mut series_values: HashMap<String, Vec<f64>> = HashMap::new();
    let mut series_labels: HashMap<String, String> = HashMap::new();
    let mut series_project_sets: HashMap<String, Vec<HashSet<i64>>> = HashMap::new();

    let project_names: HashMap<i64, String> = {
        let mut stmt = conn.prepare("SELECT id, name FROM projects")?;
        let collected = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        collected
    };

    let metric_name = match metric {
        Metric::Sessions => "sessions",
        Metric::Tokens => "tokens",
        Metric::TokensWithCache => "tokens_with_cache",
        Metric::Cost => "cost",
        Metric::ToolCalls => "tool_calls",
        Metric::ActiveProjects => "active_projects",
        Metric::Corrections => "corrections",
        Metric::Errors => "errors",
    };
    let breakdown_name = match breakdown {
        Breakdown::None => "none",
        Breakdown::Model => "model",
        Breakdown::Family => "family",
        Breakdown::Source => "source",
        Breakdown::Project => "project",
    };

    let key_for = |source: &str, project_id: i64, model_key: &str| -> (String, String) {
        match breakdown {
            Breakdown::None => ("total".to_string(), "Total".to_string()),
            Breakdown::Model => {
                let label = if model_key == "Multiple models" {
                    "Multiple models".to_string()
                } else {
                    model_key.to_string()
                };
                (model_key.to_string(), label)
            }
            Breakdown::Family => {
                if model_key == "Multiple models" {
                    ("multiple".to_string(), "Multiple models".to_string())
                } else {
                    // The sessions path pre-maps models to families in SQL;
                    // the model_usage path passes raw model names. Accept both.
                    let fam = match model_key {
                        "claude" | "gemini" | "openai" | "deepseek" | "open" | "other" => model_key,
                        other => model_family(other),
                    };
                    (fam.to_string(), family_display_name(fam).to_string())
                }
            }
            Breakdown::Source => (source.to_string(), display_name_for(source)),
            Breakdown::Project => {
                if project_id > 0 {
                    let label = project_names
                        .get(&project_id)
                        .cloned()
                        .unwrap_or_else(|| format!("Project #{project_id}"));
                    (format!("p:{project_id}"), label)
                } else {
                    ("unassigned".to_string(), "Unassigned".to_string())
                }
            }
        }
    };

    // Session-derived metrics (sessions, tool calls, corrections, errors, active projects).
    {
        let raw_expr = if granularity == "hour" {
            "substr(s.started_at,1,13) || ':00:00'"
        } else {
            "substr(s.started_at,1,10)"
        };
        // When breaking down by family, map model names to families inside
        // SQL so multi-model sessions are attributed by distinct *families*,
        // not distinct models (a session using two Claude models still counts
        // as Claude). Mirrors model_family() in analytics.rs.
        let family_expr = |col: &str| -> String {
            format!(
                "CASE \
                 WHEN lower({col}) LIKE '%claude%' OR lower({col}) LIKE '%opus%' OR lower({col}) LIKE '%sonnet%' OR lower({col}) LIKE '%haiku%' OR lower({col}) LIKE '%fable%' THEN 'claude' \
                 WHEN lower({col}) LIKE '%gemini%' OR lower({col}) LIKE '%hydrogen%' OR lower({col}) LIKE '%neon%' THEN 'gemini' \
                 WHEN lower({col}) LIKE '%gpt%' OR lower({col}) LIKE '%codex%' OR lower({col}) LIKE '%o1%' OR lower({col}) LIKE '%o3%' OR lower({col}) LIKE '%o4%' THEN 'openai' \
                 WHEN lower({col}) LIKE '%deepseek%' THEN 'deepseek' \
                 WHEN lower({col}) LIKE '%minimax%' OR lower({col}) LIKE '%qwen%' OR lower({col}) LIKE '%llama%' OR lower({col}) LIKE '%kimi%' OR lower({col}) LIKE '%mistral%' OR lower({col}) LIKE '%openrouter%' OR lower({col}) LIKE '%space-bunny%' OR lower({col}) LIKE '%muse%' OR lower({col}) LIKE '%beam%' OR lower({col}) LIKE '%auto%' THEN 'open' \
                 ELSE 'other' END"
            )
        };
        let (model_key_expr, mm_subquery) = if breakdown == Breakdown::Family {
            let fam_model = family_expr("model");
            let fam_primary = family_expr("s.primary_model");
            (
                format!(
                    "CASE \
                       WHEN mm.c = 1 THEN mm.single_model \
                       WHEN mm.c > 1 THEN 'Multiple models' \
                       WHEN s.primary_model IS NULL OR s.primary_model = '' THEN 'unknown' \
                       ELSE {fam_primary} \
                     END"
                ),
                format!(
                    "SELECT session_id, COUNT(DISTINCT {fam_model}) AS c, MIN({fam_model}) AS single_model \
                     FROM model_usage WHERE model != '<synthetic>' GROUP BY session_id"
                ),
            )
        } else {
            (
                "CASE \
                   WHEN mm.c = 1 THEN mm.single_model \
                   WHEN mm.c > 1 THEN 'Multiple models' \
                   ELSE COALESCE(NULLIF(s.primary_model, ''), 'unknown') \
                 END"
                .to_string(),
                "SELECT session_id, COUNT(DISTINCT model) AS c, MIN(model) AS single_model \
                 FROM model_usage WHERE model != '<synthetic>' GROUP BY session_id"
                    .to_string(),
            )
        };
        let sql = format!(
            "SELECT {raw_expr} AS raw_bucket,
                    s.source_name,
                    COALESCE(s.project_id, 0) AS pid,
                    {model_key_expr} AS model_key,
                    COUNT(*) AS sessions,
                    COALESCE(SUM(s.tool_call_count), 0) AS tool_calls,
                    COALESCE(SUM(s.correction_signals), 0) AS corrections,
                    COALESCE(SUM(s.error_signals), 0) AS errors
             FROM sessions s
             LEFT JOIN ({mm_subquery}) mm ON mm.session_id = s.id
             WHERE s.started_at IS NOT NULL AND s.started_at != ''
               AND (?1 IS NULL OR substr(s.started_at,1,10) >= ?1)
               AND (?2 IS NULL OR substr(s.started_at,1,10) <= ?2)
             GROUP BY raw_bucket, s.source_name, pid, model_key"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut rows = stmt.query(params![range.from, range.to])?;
        while let Some(row) = rows.next()? {
            let raw: String = row.get(0)?;
            let source: String = row.get(1)?;
            let pid: i64 = row.get(2)?;
            let model_key: String = row.get(3)?;
            let sessions: i64 = row.get(4)?;
            let tool_calls: i64 = row.get(5)?;
            let corrections: i64 = row.get(6)?;
            let errors: i64 = row.get(7)?;
            let Some(bkey) = bucket_key(&raw, &granularity) else {
                continue;
            };
            let Some(&idx) = bucket_index.get(&bkey) else {
                continue;
            };
            buckets[idx].sessions += sessions;
            buckets[idx].tool_calls += tool_calls;
            buckets[idx].corrections += corrections;
            buckets[idx].errors += errors;
            if pid > 0 {
                project_sets[idx].insert(pid);
            }
            let (key, label) = key_for(&source, pid, &model_key);
            series_labels.entry(key.clone()).or_insert(label);
            let value = match metric {
                Metric::Sessions => sessions as f64,
                Metric::ToolCalls => tool_calls as f64,
                Metric::Corrections => corrections as f64,
                Metric::Errors => errors as f64,
                _ => 0.0,
            };
            if matches!(metric, Metric::ActiveProjects) {
                let sets = series_project_sets
                    .entry(key)
                    .or_insert_with(|| vec![HashSet::new(); buckets.len()]);
                if pid > 0 {
                    sets[idx].insert(pid);
                }
            } else if matches!(
                metric,
                Metric::Sessions | Metric::ToolCalls | Metric::Corrections | Metric::Errors
            ) {
                let values = series_values
                    .entry(key)
                    .or_insert_with(|| vec![0.0; buckets.len()]);
                values[idx] += value;
            }
        }
    }

    // Usage-derived metrics (tokens and estimated cost).
    if granularity == "hour" {
        // Same attribution rules as `analytics::get_hourly_usage`: events fall
        // back to the session's primary model, zero-token rows are skipped, and
        // model names are normalized below before pricing and grouping.
        let sql = "SELECT substr(e.timestamp,1,13) || ':00:00' AS raw_bucket,
                          COALESCE(NULLIF(e.model, ''), NULLIF(s.primary_model, ''), 'unknown') AS model,
                          COALESCE(NULLIF(s.source_name, ''), 'unknown') AS source_name,
                          COALESCE(s.project_id, 0) AS pid,
                          COALESCE(SUM(e.input_tokens), 0),
                          COALESCE(SUM(e.output_tokens), 0),
                          COALESCE(SUM(e.cache_read_tokens), 0),
                          COALESCE(SUM(e.cache_write_tokens), 0),
                          COALESCE(SUM(e.cache_write_1h_tokens), 0),
                          SUM(e.cost_usd)
                   FROM events e
                   LEFT JOIN sessions s ON s.id = e.session_id
                   WHERE e.timestamp IS NOT NULL AND e.timestamp >= '2020-01-01'
                     AND (e.input_tokens + e.output_tokens + e.cache_read_tokens + e.cache_write_tokens) > 0
                     AND (?1 IS NULL OR substr(e.timestamp,1,10) >= ?1)
                     AND (?2 IS NULL OR substr(e.timestamp,1,10) <= ?2)
                   GROUP BY raw_bucket, model, source_name, pid, e.cost_usd IS NULL";
        let mut stmt = conn.prepare(sql)?;
        let mut rows = stmt.query(params![range.from, range.to])?;
        while let Some(row) = rows.next()? {
            let raw: String = row.get(0)?;
            let raw_model: String = row.get(1)?;
            let model = crate::adapters::normalize_model_name(&raw_model).unwrap_or(raw_model);
            if model.eq_ignore_ascii_case("<synthetic>") {
                continue;
            }
            let source: String = row.get(2)?;
            let pid: i64 = row.get(3)?;
            let in_tok: i64 = row.get(4)?;
            let out_tok: i64 = row.get(5)?;
            let cache_r: i64 = row.get(6)?;
            let cache_w: i64 = row.get(7)?;
            let tokens = in_tok + out_tok;
            let cached = cache_r + cache_w;
            let cost = match row.get::<_, Option<f64>>(9)? {
                Some(cost) => cost,
                None => crate::rates::table()
                    .cost(&crate::rates::Usage {
                        model: &model,
                        input: in_tok,
                        output: out_tok,
                        cache_read: cache_r,
                        cache_write: cache_w,
                        cache_write_1h: row.get(8)?,
                        ..Default::default()
                    })
                    .unwrap_or(0.0),
            };
            let Some(bkey) = bucket_key(&raw, &granularity) else {
                continue;
            };
            let Some(&idx) = bucket_index.get(&bkey) else {
                continue;
            };
            buckets[idx].tokens += tokens;
            buckets[idx].cache_tokens += cached;
            buckets[idx].cost_usd += cost;
            if matches!(
                metric,
                Metric::Tokens | Metric::TokensWithCache | Metric::Cost
            ) {
                let (key, label) = key_for(&source, pid, &model);
                series_labels.entry(key.clone()).or_insert(label);
                let values = series_values
                    .entry(key)
                    .or_insert_with(|| vec![0.0; buckets.len()]);
                values[idx] += match metric {
                    Metric::Tokens => tokens as f64,
                    Metric::TokensWithCache => (tokens + cached) as f64,
                    _ => cost,
                };
            }
        }
    } else {
        let sql = "SELECT mu.day, mu.model, COALESCE(s.source_name, 'unknown'), COALESCE(s.project_id, 0),
                          COALESCE(SUM(mu.input_tokens + mu.output_tokens), 0),
                          COALESCE(SUM(mu.estimated_cost_usd), 0.0),
                          COALESCE(SUM(mu.cache_read_tokens + mu.cache_write_tokens), 0)
                   FROM model_usage mu
                   LEFT JOIN sessions s ON s.id = mu.session_id
                   WHERE mu.day != '1970-01-01'
                     AND mu.model != '<synthetic>'
                     AND (?1 IS NULL OR mu.day >= ?1)
                     AND (?2 IS NULL OR mu.day <= ?2)
                   GROUP BY mu.day, mu.model, COALESCE(s.source_name, 'unknown'), COALESCE(s.project_id, 0)";
        let mut stmt = conn.prepare(sql)?;
        let mut rows = stmt.query(params![range.from, range.to])?;
        while let Some(row) = rows.next()? {
            let raw: String = row.get(0)?;
            let model: String = row.get(1)?;
            let source: String = row.get(2)?;
            let pid: i64 = row.get(3)?;
            let tokens: i64 = row.get(4)?;
            let cost: f64 = row.get(5)?;
            let cached: i64 = row.get(6)?;
            let Some(bkey) = bucket_key(&raw, &granularity) else {
                continue;
            };
            let Some(&idx) = bucket_index.get(&bkey) else {
                continue;
            };
            buckets[idx].tokens += tokens;
            buckets[idx].cache_tokens += cached;
            buckets[idx].cost_usd += cost;
            if matches!(
                metric,
                Metric::Tokens | Metric::TokensWithCache | Metric::Cost
            ) {
                let (key, label) = key_for(&source, pid, &model);
                series_labels.entry(key.clone()).or_insert(label);
                let values = series_values
                    .entry(key)
                    .or_insert_with(|| vec![0.0; buckets.len()]);
                values[idx] += match metric {
                    Metric::Tokens => tokens as f64,
                    Metric::TokensWithCache => (tokens + cached) as f64,
                    _ => cost,
                };
            }
        }
    }

    for (idx, bucket) in buckets.iter_mut().enumerate() {
        bucket.active_projects = project_sets[idx].len() as i64;
    }

    let series = if breakdown == Breakdown::None {
        let values: Vec<f64> = buckets.iter().map(|b| metric.value(b)).collect();
        let total = values.iter().sum();
        vec![EvolutionSeries {
            key: "total".to_string(),
            label: "Total".to_string(),
            values,
            total,
        }]
    } else if metric == Metric::ActiveProjects {
        let mut out: Vec<EvolutionSeries> = series_project_sets
            .into_iter()
            .map(|(key, sets)| {
                let values: Vec<f64> = sets.iter().map(|s| s.len() as f64).collect();
                let total = values.iter().sum();
                EvolutionSeries {
                    label: series_labels
                        .get(&key)
                        .cloned()
                        .unwrap_or_else(|| key.clone()),
                    key,
                    values,
                    total,
                }
            })
            .collect();
        out.sort_by(|a, b| {
            b.total
                .partial_cmp(&a.total)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out
    } else {
        let mut out: Vec<EvolutionSeries> = series_values
            .into_iter()
            .map(|(key, values)| {
                let total = values.iter().sum();
                EvolutionSeries {
                    label: series_labels
                        .get(&key)
                        .cloned()
                        .unwrap_or_else(|| key.clone()),
                    key,
                    values,
                    total,
                }
            })
            .collect();
        out.sort_by(|a, b| {
            b.total
                .partial_cmp(&a.total)
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        out
    };

    let sources = build_source_history(conn, range, today)?;
    let models = build_model_history(conn, range)?;
    let multi_model_sessions = count_multi_model_sessions(conn, range)?;
    let model_transitions = build_model_transitions(conn, range)?;
    let projects = build_project_lifecycle(conn, range, today)?;

    Ok(EvolutionResponse {
        range_from: range.from.clone(),
        range_to: range.to.clone(),
        granularity,
        metric: metric_name.to_string(),
        breakdown: breakdown_name.to_string(),
        buckets,
        series,
        sources,
        models,
        model_transitions,
        multi_model_sessions,
        projects,
        returning_gap_days: RETURNING_GAP_DAYS,
    })
}

fn build_source_history(
    conn: &Connection,
    range: &DateRange,
    today: NaiveDate,
) -> Result<Vec<SourceHistory>> {
    let recent_to = day_string(today);
    let recent_from = day_string(today - Duration::days(29));
    let mut all_stats: HashMap<String, (Option<String>, Option<String>, i64, i64)> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT source_name,
                    MIN(CASE WHEN started_at IS NOT NULL AND started_at != '' THEN started_at END),
                    MAX(CASE WHEN started_at IS NOT NULL AND started_at != '' THEN started_at END),
                    COUNT(DISTINCT CASE WHEN started_at IS NOT NULL AND started_at != '' THEN substr(started_at,1,10) END),
                    COUNT(DISTINCT CASE WHEN started_at IS NOT NULL AND started_at != '' THEN substr(started_at,1,7) END)
             FROM sessions GROUP BY source_name",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            all_stats.insert(r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?));
        }
    }
    let mut range_sessions: HashMap<String, (i64, i64)> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT source_name,
                    SUM(CASE WHEN (?1 IS NULL OR substr(started_at,1,10) >= ?1)
                              AND (?2 IS NULL OR substr(started_at,1,10) <= ?2) THEN 1 ELSE 0 END),
                    SUM(CASE WHEN substr(started_at,1,10) >= ?3 AND substr(started_at,1,10) <= ?4 THEN 1 ELSE 0 END)
             FROM sessions
             WHERE started_at IS NOT NULL AND started_at != ''
             GROUP BY source_name",
        )?;
        let mut rows = stmt.query(params![range.from, range.to, recent_from, recent_to])?;
        while let Some(r) = rows.next()? {
            range_sessions.insert(r.get(0)?, (r.get(1)?, r.get(2)?));
        }
    }
    let mut range_tokens: HashMap<String, (i64, f64, i64)> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT COALESCE(s.source_name, 'unknown'),
                    COALESCE(SUM(CASE WHEN (?1 IS NULL OR mu.day >= ?1)
                                       AND (?2 IS NULL OR mu.day <= ?2)
                                      THEN mu.input_tokens + mu.output_tokens + mu.cache_read_tokens + mu.cache_write_tokens ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN (?1 IS NULL OR mu.day >= ?1)
                                       AND (?2 IS NULL OR mu.day <= ?2)
                                      THEN mu.estimated_cost_usd ELSE 0 END), 0.0),
                    COALESCE(SUM(CASE WHEN mu.day >= ?3 AND mu.day <= ?4
                                      THEN mu.input_tokens + mu.output_tokens + mu.cache_read_tokens + mu.cache_write_tokens ELSE 0 END), 0)
             FROM model_usage mu
             LEFT JOIN sessions s ON s.id = mu.session_id
             WHERE mu.day != '1970-01-01' AND mu.model != '<synthetic>'
             GROUP BY COALESCE(s.source_name, 'unknown')",
        )?;
        let mut rows = stmt.query(params![range.from, range.to, recent_from, recent_to])?;
        while let Some(r) = rows.next()? {
            range_tokens.insert(r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?));
        }
    }
    let mut names: BTreeSet<String> = BTreeSet::new();
    {
        let mut stmt = conn.prepare("SELECT name FROM sources")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        for row in rows {
            names.insert(row?);
        }
    }
    names.extend(all_stats.keys().cloned());
    names.extend(range_sessions.keys().cloned());

    let total_range_tokens: i64 = range_tokens.values().map(|v| v.0).sum();
    let total_recent_tokens: i64 = range_tokens.values().map(|v| v.2).sum();

    let mut out = Vec::new();
    for name in names {
        let (first, last, active_days, active_months) =
            all_stats.get(&name).cloned().unwrap_or((None, None, 0, 0));
        let (sessions, recent_sessions) = range_sessions.get(&name).cloned().unwrap_or((0, 0));
        let (tokens, cost, recent_tokens) = range_tokens.get(&name).cloned().unwrap_or((0, 0.0, 0));
        out.push(SourceHistory {
            display_name: display_name_for(&name),
            name,
            first_observed: first,
            last_observed: last,
            active_days,
            active_months,
            sessions,
            tokens,
            estimated_cost_usd: cost,
            recent_sessions,
            recent_tokens,
            recent_usage_share: if total_recent_tokens > 0 {
                recent_tokens as f64 / total_recent_tokens as f64
            } else {
                0.0
            },
            historical_usage_share: if total_range_tokens > 0 {
                tokens as f64 / total_range_tokens as f64
            } else {
                0.0
            },
            has_recent_activity: recent_sessions > 0 || recent_tokens > 0,
        });
    }
    out.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.name.cmp(&b.name)));
    Ok(out)
}

fn build_model_history(conn: &Connection, range: &DateRange) -> Result<Vec<ModelHistory>> {
    let mut monthly: HashMap<String, Vec<ModelMonthUsage>> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT model, substr(day,1,7) AS month,
                    COUNT(DISTINCT session_id),
                    COALESCE(SUM(input_tokens + output_tokens + cache_read_tokens + cache_write_tokens), 0),
                    COALESCE(SUM(estimated_cost_usd), 0.0)
             FROM model_usage
             WHERE day != '1970-01-01' AND model != '<synthetic>'
               AND (?1 IS NULL OR day >= ?1)
               AND (?2 IS NULL OR day <= ?2)
             GROUP BY model, month
             ORDER BY month ASC, model ASC",
        )?;
        let mut rows = stmt.query(params![range.from, range.to])?;
        while let Some(r) = rows.next()? {
            let model: String = r.get(0)?;
            monthly.entry(model).or_default().push(ModelMonthUsage {
                month: r.get(1)?,
                sessions: r.get(2)?,
                tokens: r.get(3)?,
                cost_usd: r.get(4)?,
            });
        }
    }
    let total_sessions_range: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sessions WHERE started_at IS NOT NULL AND started_at != ''
         AND (?1 IS NULL OR substr(started_at,1,10) >= ?1)
         AND (?2 IS NULL OR substr(started_at,1,10) <= ?2)",
        params![range.from, range.to],
        |r| r.get(0),
    )?;
    let mut stmt = conn.prepare(
        "SELECT model, MIN(day), MAX(day),
                COUNT(DISTINCT session_id),
                COALESCE(SUM(turns), 0),
                COALESCE(SUM(input_tokens), 0),
                COALESCE(SUM(output_tokens), 0),
                COALESCE(SUM(cache_read_tokens), 0),
                COALESCE(SUM(input_tokens + output_tokens + cache_read_tokens + cache_write_tokens), 0),
                COALESCE(SUM(estimated_cost_usd), 0.0)
         FROM model_usage
         WHERE day != '1970-01-01' AND model != '<synthetic>'
           AND (?1 IS NULL OR day >= ?1)
           AND (?2 IS NULL OR day <= ?2)
         GROUP BY model",
    )?;
    let mut rows = stmt.query(params![range.from, range.to])?;
    let mut raw_models = Vec::new();
    let mut total_tokens: i64 = 0;
    let mut total_cost: f64 = 0.0;
    while let Some(r) = rows.next()? {
        let model: String = r.get(0)?;
        let sessions: i64 = r.get(3)?;
        let tokens: i64 = r.get(8)?;
        let cost: f64 = r.get(9)?;
        total_tokens += tokens;
        total_cost += cost;
        raw_models.push(ModelHistory {
            model_family: model_family(&model).to_string(),
            raw_model: model.clone(),
            model: model.clone(),
            first_observed: r.get(1)?,
            last_observed: r.get(2)?,
            sessions,
            turns: r.get(4)?,
            input_tokens: r.get(5)?,
            output_tokens: r.get(6)?,
            cache_read_tokens: r.get(7)?,
            tokens,
            estimated_cost_usd: cost,
            token_share: 0.0,
            session_share: 0.0,
            cost_share: 0.0,
            monthly_usage: monthly.remove(&model).unwrap_or_default(),
        });
    }
    for model in raw_models.iter_mut() {
        model.token_share = if total_tokens > 0 {
            model.tokens as f64 / total_tokens as f64
        } else {
            0.0
        };
        model.cost_share = if total_cost > 0.0 {
            model.estimated_cost_usd / total_cost
        } else {
            0.0
        };
        model.session_share = if total_sessions_range > 0 {
            model.sessions as f64 / total_sessions_range as f64
        } else {
            0.0
        };
    }
    raw_models.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.model.cmp(&b.model)));
    Ok(raw_models)
}

fn count_multi_model_sessions(conn: &Connection, range: &DateRange) -> Result<i64> {
    let count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM (
            SELECT session_id
            FROM model_usage
            WHERE day != '1970-01-01' AND model != '<synthetic>'
              AND (?1 IS NULL OR day >= ?1)
              AND (?2 IS NULL OR day <= ?2)
            GROUP BY session_id
            HAVING COUNT(DISTINCT model) > 1
         )",
        params![range.from, range.to],
        |r| r.get(0),
    )?;
    Ok(count)
}

fn build_model_transitions(conn: &Connection, range: &DateRange) -> Result<Vec<ModelTransition>> {
    let mut stmt = conn.prepare(
        "WITH seq_models AS (
            SELECT session_id, seq, model,
                   LAG(model) OVER (PARTITION BY session_id ORDER BY seq) AS prev_model
            FROM events
            WHERE model IS NOT NULL AND model != '' AND model != 'unknown' AND model != '<synthetic>'
              AND (?1 IS NULL OR substr(timestamp,1,10) >= ?1)
              AND (?2 IS NULL OR substr(timestamp,1,10) <= ?2)
         )
         SELECT prev_model, model, COUNT(*)
         FROM seq_models
         WHERE prev_model IS NOT NULL AND prev_model != model
         GROUP BY prev_model, model
         ORDER BY COUNT(*) DESC, prev_model ASC, model ASC
         LIMIT 20",
    )?;
    let rows = stmt
        .query_map(params![range.from, range.to], |r| {
            Ok(ModelTransition {
                from_model: r.get(0)?,
                to_model: r.get(1)?,
                count: r.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn build_project_lifecycle(
    conn: &Connection,
    range: &DateRange,
    today: NaiveDate,
) -> Result<Vec<ProjectLifecycle>> {
    let project_meta: HashMap<i64, (String, String)> = {
        let mut stmt = conn.prepare("SELECT id, name, root_path FROM projects")?;
        let collected = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    (r.get::<_, String>(1)?, r.get::<_, String>(2)?),
                ))
            })?
            .collect::<rusqlite::Result<HashMap<_, _>>>()?;
        collected
    };

    // All-time activity dates per project for lifecycle fields.
    let mut project_dates: HashMap<i64, BTreeSet<String>> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT project_id, substr(started_at,1,10)
             FROM sessions
             WHERE project_id IS NOT NULL AND started_at IS NOT NULL AND started_at != ''",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let pid: i64 = r.get(0)?;
            let day: String = r.get(1)?;
            project_dates.entry(pid).or_default().insert(day);
        }
    }

    let mut range_sessions: HashMap<i64, (i64, i64, i64, i64)> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT project_id, COUNT(*), COALESCE(SUM(tool_call_count),0),
                    COALESCE(SUM(correction_signals),0), COALESCE(SUM(error_signals),0)
             FROM sessions
             WHERE project_id IS NOT NULL
               AND started_at IS NOT NULL AND started_at != ''
               AND (?1 IS NULL OR substr(started_at,1,10) >= ?1)
               AND (?2 IS NULL OR substr(started_at,1,10) <= ?2)
             GROUP BY project_id",
        )?;
        let mut rows = stmt.query(params![range.from, range.to])?;
        while let Some(r) = rows.next()? {
            range_sessions.insert(r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?));
        }
    }

    let mut range_usage: HashMap<i64, (i64, f64, BTreeSet<String>)> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT s.project_id, mu.model,
                    COALESCE(SUM(mu.input_tokens + mu.output_tokens + mu.cache_read_tokens + mu.cache_write_tokens), 0),
                    COALESCE(SUM(mu.estimated_cost_usd), 0.0)
             FROM model_usage mu
             JOIN sessions s ON s.id = mu.session_id
             WHERE s.project_id IS NOT NULL
               AND mu.day != '1970-01-01' AND mu.model != '<synthetic>'
               AND (?1 IS NULL OR mu.day >= ?1)
               AND (?2 IS NULL OR mu.day <= ?2)
             GROUP BY s.project_id, mu.model",
        )?;
        let mut rows = stmt.query(params![range.from, range.to])?;
        while let Some(r) = rows.next()? {
            let pid: i64 = r.get(0)?;
            let model: String = r.get(1)?;
            let tokens: i64 = r.get(2)?;
            let cost: f64 = r.get(3)?;
            let entry = range_usage
                .entry(pid)
                .or_insert_with(|| (0, 0.0, BTreeSet::new()));
            entry.0 += tokens;
            entry.1 += cost;
            entry.2.insert(model);
        }
    }

    let mut project_ids: BTreeSet<i64> = BTreeSet::new();
    project_ids.extend(range_sessions.keys());
    project_ids.extend(range_usage.keys());
    if range.is_empty() {
        project_ids.extend(project_meta.keys());
    }

    let mut out = Vec::new();
    for pid in project_ids {
        let Some((name, root_path)) = project_meta.get(&pid).cloned() else {
            continue;
        };
        let dates = project_dates.get(&pid).cloned().unwrap_or_default();
        let first_activity = dates.iter().next().cloned();
        let last_activity = dates.iter().next_back().cloned();
        let active_days = dates.len() as i64;
        let mut longest_gap = 0i64;
        let mut prev: Option<NaiveDate> = None;
        for d in &dates {
            if let Some(date) = parse_day(d) {
                if let Some(prev_date) = prev {
                    longest_gap = longest_gap.max((date - prev_date).num_days());
                }
                prev = Some(date);
            }
        }
        let returning = longest_gap >= RETURNING_GAP_DAYS;
        let days_since_last_activity = last_activity
            .as_deref()
            .and_then(parse_day)
            .map(|d| (today - d).num_days().max(0));
        let (sessions, tool_calls, corrections, errors) =
            range_sessions.get(&pid).cloned().unwrap_or((0, 0, 0, 0));
        let (total_tokens, estimated_cost_usd, models) = range_usage
            .get(&pid)
            .cloned()
            .unwrap_or((0, 0.0, BTreeSet::new()));
        out.push(ProjectLifecycle {
            id: pid,
            name,
            root_path,
            first_activity,
            last_activity,
            active_days,
            sessions,
            models: models.into_iter().collect(),
            total_tokens,
            estimated_cost_usd,
            tool_calls,
            corrections,
            errors,
            days_since_last_activity,
            returning,
            longest_gap_days: longest_gap,
        });
    }
    out.sort_by(|a, b| {
        b.last_activity
            .cmp(&a.last_activity)
            .then_with(|| a.name.cmp(&b.name))
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::memory_db;

    fn seed_evolution_data(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO projects (id,name,root_path,created_at,updated_at) VALUES
                (1,'p1','/tmp/synthetic/p1','2026-01-01','2026-01-01'),
                (2,'p2','/tmp/synthetic/p2','2026-01-01','2026-01-01'),
                (3,'p3','/tmp/synthetic/p3','2026-01-01','2026-01-01');
             INSERT INTO sessions (id,source_name,project_id,title,primary_model,started_at,tool_call_count,correction_signals,error_signals,input_tokens,output_tokens,estimated_cost_usd) VALUES
                ('s1','claude_code',1,'One','claude-opus-5-5','2026-01-01T10:00:00Z',2,1,0,100,20,0.01),
                ('s2','claude_code',1,'Two','claude-sonnet-5-5','2026-03-15T10:00:00Z',1,0,1,200,40,0.02),
                ('s3','gemini_cli',2,'Three','gemini-4-neon-medium','2026-03-16T10:00:00Z',3,0,0,300,60,0.03);
             INSERT INTO model_usage (session_id,model,day,input_tokens,output_tokens,cache_read_tokens,turns,estimated_cost_usd) VALUES
                ('s1','claude-opus-5-5','2026-01-01',100,20,0,1,0.01),
                ('s2','claude-sonnet-5-5','2026-03-15',200,40,0,1,0.02),
                ('s3','gemini-4-neon-medium','2026-03-16',300,60,0,1,0.03),
                ('s3','deepseek-v4-pro','2026-03-16',50,10,0,1,0.005);
             INSERT INTO events (session_id,seq,timestamp,role,event_type,model,content) VALUES
                ('s3',1,'2026-03-16T10:00:00Z','assistant','message','gemini-4-neon-medium','a'),
                ('s3',2,'2026-03-16T10:00:01Z','assistant','message','deepseek-v4-pro','b');",
        )
        .unwrap();
    }

    #[test]
    fn evolution_reports_sources_models_projects_and_returning_gap() {
        let conn = memory_db();
        seed_evolution_data(&conn);
        let range = DateRange::default();
        let ev =
            get_evolution(&conn, &range, Some("tokens"), Some("model"), Some("month")).unwrap();
        assert!(!ev.buckets.is_empty());
        assert_eq!(ev.multi_model_sessions, 1);
        assert!(ev.series.iter().any(|s| s.key == "claude-opus-5-5"));
        assert!(ev
            .sources
            .iter()
            .any(|s| s.name == "claude_code" && s.sessions == 2));
        let p1 = ev.projects.iter().find(|p| p.id == 1).unwrap();
        assert!(p1.returning);
        assert!(p1.longest_gap_days >= 60);
        assert_eq!(ev.returning_gap_days, 60);
        let p2 = ev.projects.iter().find(|p| p.id == 2).unwrap();
        assert!(!p2.returning);
        assert!(ev
            .model_transitions
            .iter()
            .any(|t| t.from_model == "gemini-4-neon-medium"
                && t.to_model == "deepseek-v4-pro"
                && t.count == 1));
        let gemini = ev
            .models
            .iter()
            .find(|m| m.model == "gemini-4-neon-medium")
            .unwrap();
        assert!(!gemini.monthly_usage.is_empty());
        assert_eq!(gemini.model_family, "gemini");
    }

    #[test]
    fn evolution_handles_empty_historical_ranges() {
        let conn = memory_db();
        seed_evolution_data(&conn);
        let range = DateRange::from_strs(Some("2024-01-01"), Some("2024-03-31"));
        let ev =
            get_evolution(&conn, &range, Some("sessions"), Some("none"), Some("month")).unwrap();
        assert_eq!(ev.buckets.len(), 3);
        assert!(ev.buckets.iter().all(|b| b.sessions == 0 && b.tokens == 0));
        assert!(ev.models.is_empty());
        assert!(ev.projects.is_empty());
    }
}
