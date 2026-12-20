use anyhow::Result;
use rusqlite::{params, Connection};
use serde::Serialize;

use crate::rates;

pub const PRICING_SOURCE: &str = "palinex_static_list_price";
pub const PRICING_VERSION: &str = "2026-12-20.2";
/// Source of the prices for recorded usage. The table in this file prices
/// Palinex's own benchmark runs before they start.
pub const USAGE_PRICING_SOURCE: &str = "litellm_list_price";
/// Calendar date of the per-version list-price table below.
#[allow(dead_code)]
pub const PRICE_TABLE_DATE: &str = "2026-12-20";

/// Provider/vendor prefixes (OpenRouter, Fireworks accounts, etc.) stripped
/// before matching so prefixed IDs price identically to bare model IDs.
const PROVIDER_PREFIXES: &[&str] = &[
    "accounts/fireworks/models/",
    "anthropic/",
    "openai/",
    "google/",
    "deepseek/",
    "qwen/",
    "moonshotai/",
    "z-ai/",
];

/// Lowercase a model ID and strip known provider prefixes and routing
/// suffixes. Returns the bare model ID plus whether the `:free` tier was set.
fn normalize_model_id(raw: &str) -> (String, bool) {
    let mut m = raw.trim().to_lowercase();
    loop {
        let mut stripped = false;
        for prefix in PROVIDER_PREFIXES {
            if let Some(rest) = m.strip_prefix(prefix) {
                m = rest.to_string();
                stripped = true;
            }
        }
        if !stripped {
            break;
        }
    }
    let mut free_tier = false;
    for suffix in [":free", "-free", ":batch"] {
        if let Some(rest) = m.strip_suffix(suffix) {
            m = rest.to_string();
            if suffix != ":batch" {
                free_tier = true;
            }
        }
    }
    (m, free_tier)
}

#[derive(Debug, Clone, Serialize)]
pub struct PriceEstimate {
    pub cost_usd: Option<f64>,
    pub pricing_source: &'static str,
    pub pricing_version: &'static str,
    pub pricing_status: &'static str,
    pub pricing_coverage: f64,
    pub matched_rule: &'static str,
}

fn unknown_estimate() -> PriceEstimate {
    PriceEstimate {
        cost_usd: None,
        pricing_source: PRICING_SOURCE,
        pricing_version: PRICING_VERSION,
        pricing_status: "unknown_model",
        pricing_coverage: 0.0,
        matched_rule: "unknown_model",
    }
}

#[allow(clippy::too_many_arguments)]
fn known_estimate(
    model: &str,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_write_tokens: i64,
    in_rate: f64,
    out_rate: f64,
    cache_read_rate: f64,
    matched_rule: &'static str,
) -> PriceEstimate {
    let m = model.to_lowercase();
    let cache_write_rate = in_rate * 1.25;
    let cost = ((input_tokens as f64) * in_rate
        + (output_tokens as f64) * out_rate
        + (cache_read_tokens as f64) * cache_read_rate
        + (cache_write_tokens as f64) * cache_write_rate)
        / 1_000_000.0;
    let _ = m;
    PriceEstimate {
        cost_usd: Some(cost),
        pricing_source: PRICING_SOURCE,
        pricing_version: PRICING_VERSION,
        pricing_status: "estimated",
        pricing_coverage: 1.0,
        matched_rule,
    }
}

fn free_tier_estimate() -> PriceEstimate {
    PriceEstimate {
        cost_usd: Some(0.0),
        pricing_source: PRICING_SOURCE,
        pricing_version: PRICING_VERSION,
        pricing_status: "estimated",
        pricing_coverage: 1.0,
        matched_rule: "free_tier",
    }
}

/// Price recorded usage from the LiteLLM list (see `rates`). Callers pass one
/// request at a time where they can, because long prompts cost more.
pub fn estimate_usage(usage: &rates::Usage) -> PriceEstimate {
    let cost_usd = rates::table().cost(usage);
    PriceEstimate {
        cost_usd,
        pricing_source: usage_price_source(usage.reported_cost),
        pricing_version: usage_pricing_version(),
        pricing_status: usage_status(cost_usd.is_some()),
        pricing_coverage: if cost_usd.is_some() { 1.0 } else { 0.0 },
        matched_rule: "litellm",
    }
}

pub fn usage_pricing_version() -> &'static str {
    rates::table().version()
}

pub fn usage_status(priced: bool) -> &'static str {
    if priced {
        "estimated"
    } else {
        "unknown_model"
    }
}

fn usage_price_source(reported: Option<f64>) -> &'static str {
    if reported.is_some() {
        "agent_reported"
    } else {
        USAGE_PRICING_SOURCE
    }
}

/// Estimate API-equivalent list-price cost from recorded token counts.
/// Unknown or placeholder model labels return `cost_usd = None` instead of an
/// arbitrary fallback price. Raw token counts are never modified.
pub fn estimate_cost_usd(
    model: &str,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_write_tokens: i64,
) -> PriceEstimate {
    let (m, free_tier) = normalize_model_id(model);
    if m.is_empty()
        || m == "unknown"
        || m == "default"
        || m == "<synthetic>"
        || m.starts_with("unknown")
    {
        return unknown_estimate();
    }
    if free_tier {
        return free_tier_estimate();
    }

    let priced = |in_r: f64, out_r: f64, cache_r: f64, rule: &'static str| {
        known_estimate(
            model,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            in_r,
            out_r,
            cache_r,
            rule,
        )
    };

    if m.contains("gemini") {
        return if m.contains("gemini-4") || m.contains("gemini 4") {
            if m.contains("flash") {
                priced(0.25, 1.0, 0.06, "gemini_4_flash")
            } else if m.contains("pro") || m.contains("neon") || m.contains("hydrogen") {
                priced(2.5, 12.0, 0.6, "gemini_4_pro")
            } else {
                priced(1.25, 6.0, 0.3, "gemini_4_other")
            }
        } else if m.contains("gemini-3") || m.contains("gemini 3") {
            if m.contains("flash") {
                priced(0.15, 0.6, 0.04, "gemini_3_flash")
            } else if m.contains("pro") || m.contains("neon") || m.contains("hydrogen") {
                priced(1.25, 10.0, 0.3125, "gemini_3_pro")
            } else {
                priced(0.75, 3.0, 0.18, "gemini_3_other")
            }
        } else if m.contains("gemini-2.5") || m.contains("gemini 2.5") {
            if m.contains("flash") {
                priced(0.15, 0.6, 0.0375, "gemini_2_5_flash")
            } else if m.contains("pro") {
                priced(1.25, 10.0, 0.3125, "gemini_2_5_pro")
            } else {
                priced(0.5, 2.0, 0.1, "gemini_2_5_other")
            }
        } else if m.contains("pro") || m.contains("neon") || m.contains("hydrogen") {
            priced(1.25, 10.0, 0.3125, "gemini_pro_family")
        } else if m.contains("flash") {
            priced(0.15, 0.6, 0.0375, "gemini_flash_family")
        } else {
            priced(0.5, 2.0, 0.1, "gemini_family")
        };
    }

    // Claude list prices, USD per 1M tokens: input, output, cache read.
    let has = |versions: &[&str]| {
        versions.iter().any(|v| {
            m.contains(v) || m.contains(&v.replace('-', ".")) || m.contains(&v.replace('-', " "))
        })
    };
    if m.contains("fable") || m.contains("mythos") {
        return if has(&["5-2"]) {
            priced(8.0, 40.0, 0.20, "claude_fable_5_2")
        } else if has(&["5-1"]) {
            priced(10.0, 50.0, 0.25, "claude_fable_5_1")
        } else {
            priced(10.0, 50.0, 1.0, "claude_fable_5")
        };
    }
    if m.contains("opus") {
        return if has(&["5-5"]) {
            priced(4.0, 20.0, 0.20, "claude_opus_5_5")
        } else if m.contains("opus-5")
            || m.contains("opus 5")
            || has(&["4-5", "4-6", "4-7", "4-8", "4-9"])
        {
            priced(5.0, 25.0, 0.50, "claude_opus_5")
        } else {
            priced(15.0, 75.0, 1.50, "claude_opus_legacy")
        };
    }
    if m.contains("sonnet") {
        return if has(&["5-5"]) {
            priced(2.0, 10.0, 0.10, "claude_sonnet_5_5")
        } else if m.contains("sonnet-5") || m.contains("sonnet 5") {
            priced(2.0, 10.0, 0.20, "claude_sonnet_5")
        } else {
            priced(3.0, 15.0, 0.30, "claude_sonnet_4")
        };
    }
    if m.contains("haiku") {
        return if has(&["5-5"]) {
            // Rate for prompts up to 100K tokens; longer prompts cost more.
            priced(0.10, 0.50, 0.01, "claude_haiku_5_5")
        } else if has(&["4-5"]) {
            priced(1.0, 5.0, 0.10, "claude_haiku_4_5")
        } else {
            priced(0.8, 4.0, 0.08, "claude_haiku_legacy")
        };
    }
    if m.contains("glm") {
        if m.contains("flash") {
            return priced(0.15, 0.50, 0.03, "glm_flash");
        }
        return priced(0.4, 1.2, 0.05, "glm");
    }

    let rules: [(&str, f64, f64, f64, &'static str); 16] = [
        ("claude", 3.0, 15.0, 0.3, "claude_family"),
        ("gpt-6", 3.0, 12.0, 0.3, "openai_gpt6"),
        ("gpt-5", 2.5, 10.0, 0.25, "openai_gpt5"),
        ("codex", 2.5, 10.0, 0.25, "openai_codex"),
        ("gpt-4", 2.5, 10.0, 0.25, "openai_gpt4"),
        ("o4", 2.5, 10.0, 0.25, "openai_o4"),
        ("o3", 2.5, 10.0, 0.25, "openai_o3"),
        ("o1", 2.5, 10.0, 0.25, "openai_o1"),
        ("mistral", 0.5, 1.5, 0.05, "mistral"),
        ("kimi", 0.60, 2.50, 0.15, "kimi"),
        ("minimax", 0.6, 2.4, 0.06, "minimax"),
        ("openrouter", 0.6, 2.4, 0.06, "openrouter"),
        ("deepseek", 0.4, 1.2, 0.05, "deepseek"),
        ("qwen", 0.40, 1.20, 0.05, "qwen"),
        ("llama", 0.4, 1.2, 0.05, "llama"),
        ("space-bunny", 0.4, 1.2, 0.05, "space_bunny"),
    ];
    for (needle, in_r, out_r, cache_r, rule) in rules {
        if m.contains(needle) {
            return priced(in_r, out_r, cache_r, rule);
        }
    }
    for (needle, rule) in [("muse", "muse"), ("beam", "beam"), ("auto", "auto")] {
        if m.contains(needle) {
            return priced(0.4, 1.2, 0.05, rule);
        }
    }
    unknown_estimate()
}

#[derive(Debug, Serialize)]
pub struct PricingRecomputeSummary {
    pub rows_scanned: usize,
    pub rows_updated: usize,
    pub sessions_updated: usize,
    pub priced_rows: usize,
    pub unknown_model_rows: usize,
    pub existing_total_cost_usd: f64,
    pub corrected_total_cost_usd: f64,
    pub difference_usd: f64,
}

/// Cost and token counts of the requests behind one `model_usage` row.
#[derive(Default)]
struct EventUsage {
    tokens: [i64; 4],
    cost: f64,
    priced: bool,
}

type UsageKey = (String, String, String);

/// Price every recorded request again and add the results up per session,
/// model and day.
fn reprice_events(conn: &Connection) -> Result<std::collections::HashMap<UsageKey, EventUsage>> {
    let mut totals: std::collections::HashMap<UsageKey, EventUsage> = Default::default();
    let mut changed = Vec::new();
    {
        let mut stmt = conn.prepare(
            "SELECT e.id, e.session_id, COALESCE(e.model, s.primary_model, 'unknown'),
                    COALESCE(substr(e.timestamp, 1, 10), substr(s.started_at, 1, 10), ''),
                    e.input_tokens, e.output_tokens, e.cache_read_tokens, e.cache_write_tokens,
                    e.cache_write_1h_tokens, e.rate_model, e.speed, e.reported_cost_usd, e.cost_usd
             FROM events e JOIN sessions s ON s.id = e.session_id
             WHERE (e.input_tokens + e.output_tokens + e.cache_read_tokens + e.cache_write_tokens) > 0",
        )?;
        let mut rows = stmt.query([])?;
        while let Some(r) = rows.next()? {
            let model: String = r.get(2)?;
            let tokens: [i64; 4] = [r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?];
            let (rate_model, speed): (Option<String>, Option<String>) = (r.get(9)?, r.get(10)?);
            let cost = rates::table().cost(&rates::Usage {
                model: &model,
                rate_model: rate_model.as_deref(),
                input: tokens[0],
                output: tokens[1],
                cache_read: tokens[2],
                cache_write: tokens[3],
                cache_write_1h: r.get(8)?,
                speed: speed.as_deref(),
                reported_cost: r.get(11)?,
            });
            if cost != r.get::<_, Option<f64>>(12)? {
                changed.push((r.get::<_, i64>(0)?, cost));
            }
            let total = totals.entry((r.get(1)?, model, r.get(3)?)).or_default();
            for (sum, value) in total.tokens.iter_mut().zip(tokens) {
                *sum += value;
            }
            total.cost += cost.unwrap_or(0.0);
            total.priced |= cost.is_some();
        }
    }
    let mut update = conn.prepare("UPDATE events SET cost_usd = ?2 WHERE id = ?1")?;
    for (id, cost) in changed {
        update.execute(params![id, cost])?;
    }
    Ok(totals)
}

pub fn recompute_pricing(conn: &mut Connection) -> Result<PricingRecomputeSummary> {
    struct UsageRow {
        id: i64,
        key: UsageKey,
        tokens: [i64; 4],
        cache_write_1h: i64,
        existing: f64,
    }
    let tx = conn.transaction()?;
    let from_events = reprice_events(&tx)?;
    let rows: Vec<UsageRow> = {
        let mut stmt = tx.prepare(
            "SELECT id, session_id, model, day, input_tokens, output_tokens,
                    cache_read_tokens, cache_write_tokens, cache_write_1h_tokens,
                    estimated_cost_usd
             FROM model_usage",
        )?;
        let collected = stmt
            .query_map([], |r| {
                Ok(UsageRow {
                    id: r.get(0)?,
                    key: (r.get(1)?, r.get(2)?, r.get(3)?),
                    tokens: [r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?],
                    cache_write_1h: r.get(8)?,
                    existing: r.get(9)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        collected
    };
    let mut summary = PricingRecomputeSummary {
        rows_scanned: rows.len(),
        rows_updated: 0,
        sessions_updated: 0,
        priced_rows: 0,
        unknown_model_rows: 0,
        existing_total_cost_usd: 0.0,
        corrected_total_cost_usd: 0.0,
        difference_usd: 0.0,
    };
    for row in rows {
        // The sum over requests is exact. A row without matching requests is
        // priced as a whole.
        let (corrected, priced) = match from_events.get(&row.key) {
            Some(events) if events.tokens == row.tokens => (events.cost, events.priced),
            // Nothing to price.
            _ if row.tokens == [0; 4] => (0.0, true),
            _ => {
                let cost = rates::table().cost(&rates::Usage {
                    model: &row.key.1,
                    input: row.tokens[0],
                    output: row.tokens[1],
                    cache_read: row.tokens[2],
                    cache_write: row.tokens[3],
                    cache_write_1h: row.cache_write_1h,
                    ..Default::default()
                });
                (cost.unwrap_or(0.0), cost.is_some())
            }
        };
        summary.existing_total_cost_usd += row.existing;
        summary.corrected_total_cost_usd += corrected;
        if priced {
            summary.priced_rows += 1;
        } else {
            summary.unknown_model_rows += 1;
        }
        if (row.existing - corrected).abs() > 1e-12 {
            summary.rows_updated += 1;
        }
        tx.execute(
            "UPDATE model_usage
             SET estimated_cost_usd = ?1, pricing_source = ?2, pricing_version = ?3,
                 pricing_status = ?4, pricing_coverage = ?5
             WHERE id = ?6",
            params![
                corrected,
                USAGE_PRICING_SOURCE,
                usage_pricing_version(),
                usage_status(priced),
                if priced { 1.0 } else { 0.0 },
                row.id
            ],
        )?;
    }
    summary.difference_usd = summary.corrected_total_cost_usd - summary.existing_total_cost_usd;
    let sessions: Vec<String> = {
        let mut stmt = tx.prepare("SELECT id FROM sessions")?;
        let collected = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        collected
    };
    for sid in sessions {
        let new_cost: f64 = tx.query_row(
            "SELECT COALESCE(SUM(estimated_cost_usd), 0.0) FROM model_usage WHERE session_id = ?1",
            params![sid],
            |r| r.get(0),
        )?;
        let old_cost: f64 = tx.query_row(
            "SELECT estimated_cost_usd FROM sessions WHERE id = ?1",
            params![sid],
            |r| r.get(0),
        )?;
        if (old_cost - new_cost).abs() > 1e-12 {
            summary.sessions_updated += 1;
        }
        tx.execute(
            "UPDATE sessions SET estimated_cost_usd = ?1 WHERE id = ?2",
            params![new_cost, sid],
        )?;
    }
    tx.commit()?;
    Ok(summary)
}

/// Re-price stored usage when the pricing rules changed since it was written.
pub fn refresh_stale_pricing(conn: &mut Connection) -> Result<Option<PricingRecomputeSummary>> {
    let stale: i64 = conn.query_row(
        "SELECT COUNT(*) FROM model_usage
         WHERE pricing_status IS NULL OR pricing_version IS NULL OR pricing_version != ?1",
        params![usage_pricing_version()],
        |r| r.get(0),
    )?;
    if stale == 0 {
        return Ok(None);
    }
    recompute_pricing(conn).map(Some)
}

#[derive(Debug, Serialize)]
pub struct ModelPricingRow {
    pub model: String,
    pub rows: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub tokens_total: i64,
    pub existing_cost_usd: f64,
    pub corrected_cost_usd: f64,
    pub difference_usd: f64,
    pub pricing_status: String,
    pub pricing_version: String,
}

#[derive(Debug, Serialize)]
pub struct PricingReconciliation {
    pub pricing_source: String,
    pub pricing_version: String,
    pub rows_scanned: i64,
    pub priced_rows: i64,
    pub unknown_model_rows: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub unknown_model_tokens: i64,
    pub token_pricing_coverage: f64,
    pub existing_total_cost_usd: f64,
    pub corrected_total_cost_usd: f64,
    pub difference_usd: f64,
    pub models: Vec<ModelPricingRow>,
}

pub fn get_pricing_reconciliation(conn: &Connection) -> Result<PricingReconciliation> {
    let mut stmt = conn.prepare(
        "SELECT model, COUNT(*), COALESCE(SUM(input_tokens),0), COALESCE(SUM(output_tokens),0),
                COALESCE(SUM(cache_read_tokens),0), COALESCE(SUM(cache_write_tokens),0),
                COALESCE(SUM(estimated_cost_usd),0.0), COALESCE(SUM(cache_write_1h_tokens),0),
                COALESCE(SUM(pricing_version = ?1),0), MAX(pricing_status = 'estimated')
         FROM model_usage
         GROUP BY model
         ORDER BY COALESCE(SUM(input_tokens + output_tokens + cache_read_tokens + cache_write_tokens),0) DESC, model ASC",
    )?;
    let mut rows = stmt.query([usage_pricing_version()])?;
    let mut models = Vec::new();
    let mut totals = (
        0i64, 0i64, 0i64, 0i64, 0i64, 0i64, 0i64, 0i64, 0.0f64, 0.0f64, 0i64,
    );
    while let Some(r) = rows.next()? {
        let model: String = r.get(0)?;
        let count: i64 = r.get(1)?;
        let in_tok: i64 = r.get(2)?;
        let out_tok: i64 = r.get(3)?;
        let cache_r: i64 = r.get(4)?;
        let cache_w: i64 = r.get(5)?;
        let existing: f64 = r.get(6)?;
        let mut estimate = estimate_usage(&rates::Usage {
            model: &model,
            input: in_tok,
            output: out_tok,
            cache_read: cache_r,
            cache_write: cache_w,
            cache_write_1h: r.get(7)?,
            ..Default::default()
        });
        if r.get::<_, i64>(8)? == count {
            // Already at current prices, request by request.
            let priced = r.get::<_, Option<i64>>(9)? == Some(1);
            estimate.cost_usd = priced.then_some(existing);
            estimate.pricing_status = usage_status(priced);
        }
        let corrected = estimate.cost_usd.unwrap_or(0.0);
        let tokens_total = in_tok + out_tok + cache_r + cache_w;
        if estimate.cost_usd.is_some() {
            totals.1 += 1;
        } else {
            totals.2 += 1;
            totals.10 += tokens_total;
        }
        totals.0 += count;
        totals.3 += in_tok;
        totals.4 += out_tok;
        totals.5 += cache_r;
        totals.6 += cache_w;
        totals.8 += existing;
        totals.9 += corrected;
        models.push(ModelPricingRow {
            model,
            rows: count,
            input_tokens: in_tok,
            output_tokens: out_tok,
            cache_read_tokens: cache_r,
            cache_write_tokens: cache_w,
            tokens_total,
            existing_cost_usd: existing,
            corrected_cost_usd: corrected,
            difference_usd: corrected - existing,
            pricing_status: estimate.pricing_status.to_string(),
            pricing_version: estimate.pricing_version.to_string(),
        });
    }
    let total_tokens = totals.3 + totals.4 + totals.5 + totals.6;
    let unknown_tokens = totals.10;
    let token_pricing_coverage = if total_tokens > 0 {
        (total_tokens - unknown_tokens) as f64 / total_tokens as f64
    } else {
        1.0
    };
    Ok(PricingReconciliation {
        pricing_source: USAGE_PRICING_SOURCE.to_string(),
        pricing_version: usage_pricing_version().to_string(),
        rows_scanned: totals.0,
        priced_rows: totals.1,
        unknown_model_rows: totals.2,
        input_tokens: totals.3,
        output_tokens: totals.4,
        cache_read_tokens: totals.5,
        cache_write_tokens: totals.6,
        unknown_model_tokens: unknown_tokens,
        token_pricing_coverage,
        existing_total_cost_usd: totals.8,
        corrected_total_cost_usd: totals.9,
        difference_usd: totals.9 - totals.8,
        models,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Token counts and cost that Claude Code itself recorded for a session.
    #[test]
    fn matches_a_cost_recorded_by_claude_code() {
        let cost = estimate_usage(&rates::Usage {
            model: "claude-opus-5-5",
            input: 534,
            output: 61_028,
            cache_read: 1_678_352,
            cache_write: 172_986,
            cache_write_1h: 172_986,
            ..Default::default()
        })
        .cost_usd
        .unwrap();
        assert!((cost - 2.942_254_4).abs() < 1e-3, "{cost}");
    }
    use crate::adapters::test_support::memory_db;

    #[test]
    fn per_version_price_table_matches_dated_list_prices() {
        assert_eq!(PRICE_TABLE_DATE, "2026-12-20");

        // claude-opus-5-5: $4 input / $20 output per 1M.
        let opus55 = estimate_cost_usd("claude-opus-5-5", 1_000_000, 1_000_000, 0, 0);
        assert!((opus55.cost_usd.unwrap() - 24.0).abs() < 1e-9);
        assert_eq!(opus55.matched_rule, "claude_opus_5_5");
        assert_eq!(opus55.pricing_version, PRICING_VERSION);

        // claude-opus-4-6: $5 input / $25 output per 1M.
        let opus46 = estimate_cost_usd("claude-opus-4-6", 1_000_000, 1_000_000, 0, 0);
        assert!((opus46.cost_usd.unwrap() - 30.0).abs() < 1e-9);
        assert_eq!(opus46.matched_rule, "claude_opus_5");

        // Provider-prefixed IDs price identically to bare IDs.
        let prefixed = estimate_cost_usd("anthropic/claude-opus-5.5", 1_000_000, 1_000_000, 0, 0);
        assert!((prefixed.cost_usd.unwrap() - 24.0).abs() < 1e-9);
        assert_eq!(prefixed.matched_rule, "claude_opus_5_5");

        // glm-5.3-flash: $0.15 input / $0.50 output per 1M.
        let glm = estimate_cost_usd("glm-5.3-flash", 1_000_000, 1_000_000, 0, 0);
        assert!((glm.cost_usd.unwrap() - 0.65).abs() < 1e-9);
        assert_eq!(glm.matched_rule, "glm_flash");
        let fireworks_glm = estimate_cost_usd(
            "accounts/fireworks/models/glm-5.3-flash",
            1_000_000,
            1_000_000,
            0,
            0,
        );
        assert!((fireworks_glm.cost_usd.unwrap() - 0.65).abs() < 1e-9);

        // Other per-version rules from the dated table.
        let fable = estimate_cost_usd("claude-fable-5.2", 1_000_000, 1_000_000, 0, 0);
        assert_eq!(fable.matched_rule, "claude_fable_5_2");
        assert!((fable.cost_usd.unwrap() - 48.0).abs() < 1e-9);
        let haiku5 = estimate_cost_usd("claude-haiku-5.5", 1_000_000, 1_000_000, 0, 0);
        assert_eq!(haiku5.matched_rule, "claude_haiku_5_5");
        let legacy_haiku = estimate_cost_usd("claude-3-haiku", 1_000_000, 1_000_000, 0, 0);
        assert_eq!(legacy_haiku.matched_rule, "claude_haiku_legacy");
        let legacy_opus = estimate_cost_usd("claude-opus-4-1", 1_000_000, 1_000_000, 0, 0);
        assert_eq!(legacy_opus.matched_rule, "claude_opus_legacy");
        let sonnet = estimate_cost_usd("claude-sonnet-5-5", 1_000_000, 1_000_000, 0, 0);
        assert_eq!(sonnet.matched_rule, "claude_sonnet_5_5");
        let kimi = estimate_cost_usd("kimi-k3", 1_000_000, 1_000_000, 0, 0);
        assert_eq!(kimi.matched_rule, "kimi");
        assert!((kimi.cost_usd.unwrap() - 3.1).abs() < 1e-9);
        let qwen = estimate_cost_usd("qwen3.8-max", 1_000_000, 1_000_000, 0, 0);
        assert_eq!(qwen.matched_rule, "qwen");
    }

    #[test]
    fn free_tier_suffix_prices_at_zero_and_batch_strips() {
        // `:free` must price at $0 with the free_tier rule, even for otherwise
        // unknown model families.
        let free = estimate_cost_usd("langchain/raven-1:free", 12_345, 678, 100, 50);
        assert_eq!(free.cost_usd, Some(0.0));
        assert_eq!(free.matched_rule, "free_tier");
        assert_eq!(free.pricing_status, "estimated");

        let free_known =
            estimate_cost_usd("anthropic/claude-opus-5-5:free", 1_000_000, 1_000_000, 0, 0);
        assert_eq!(free_known.cost_usd, Some(0.0));
        assert_eq!(free_known.matched_rule, "free_tier");

        // `:batch` is a routing suffix only: it prices like the base model.
        let batch = estimate_cost_usd("openai/gpt-5:batch", 1_000_000, 1_000_000, 0, 0);
        assert_eq!(batch.matched_rule, "openai_gpt5");
        assert!((batch.cost_usd.unwrap() - 12.5).abs() < 1e-9);
    }

    #[test]
    fn unknown_models_do_not_receive_arbitrary_prices() {
        let unknown = estimate_cost_usd("mystery-model-xyz", 1000, 500, 0, 0);
        assert!(unknown.cost_usd.is_none());
        assert_eq!(unknown.pricing_status, "unknown_model");
        assert_eq!(unknown.pricing_coverage, 0.0);

        let known = estimate_cost_usd("claude-sonnet-5-5", 1_000_000, 1_000_000, 0, 0);
        assert!(known.cost_usd.unwrap() > 0.0);
        assert_eq!(known.pricing_status, "estimated");
        assert_eq!(known.pricing_version, PRICING_VERSION);
    }

    #[test]
    fn reconciliation_reports_differences_and_unknown_coverage() {
        let mut conn = memory_db();
        conn.execute("INSERT INTO sessions (id,source_name,title,estimated_cost_usd) VALUES ('s1','claude_code','S',99.0)", []).unwrap();
        conn.execute(
            "INSERT INTO model_usage (session_id,model,day,input_tokens,output_tokens,cache_read_tokens,cache_write_tokens,turns,estimated_cost_usd)
             VALUES ('s1','claude-sonnet-5-5','2026-01-01',1000000,1000000,0,0,1,99.0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO model_usage (session_id,model,day,input_tokens,output_tokens,cache_read_tokens,cache_write_tokens,turns,estimated_cost_usd)
             VALUES ('s1','mystery-model','2026-01-01',1000,500,0,0,1,1.5)",
            [],
        )
        .unwrap();
        let before = get_pricing_reconciliation(&conn).unwrap();
        assert_eq!(before.unknown_model_rows, 1);
        assert_eq!(before.unknown_model_tokens, 1500);
        assert!(before.difference_usd != 0.0);
        let recomputed = recompute_pricing(&mut conn).unwrap();
        assert_eq_rows(&recomputed);
        let after = get_pricing_reconciliation(&conn).unwrap();
        assert!((after.difference_usd).abs() < 1e-9);
        assert!(after.unknown_model_rows == 1);
        assert_eq!(after.rows_scanned, 2);
        let session_cost: f64 = conn
            .query_row(
                "SELECT estimated_cost_usd FROM sessions WHERE id='s1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!((session_cost - after.corrected_total_cost_usd).abs() < 1e-9);
    }

    /// Two short requests must not be priced as one long one.
    #[test]
    fn repricing_uses_single_requests() {
        let mut conn = memory_db();
        conn.execute_batch(
            "INSERT INTO sessions (id, source_name, title) VALUES ('s', 'claude_code', 'S');
             INSERT INTO events (session_id, seq, timestamp, role, event_type, model, content,
                                 input_tokens, reported_cost_usd)
             VALUES ('s', 1, '2026-01-01T00:00:00Z', 'assistant', 'message',
                     'claude-haiku-5-5', '', 60000, NULL),
                    ('s', 2, '2026-01-01T00:01:00Z', 'assistant', 'message',
                     'claude-haiku-5-5', '', 60000, NULL),
                    ('s', 3, '2026-01-02T00:00:00Z', 'assistant', 'message',
                     'no-such-model', '', 5, 0.75);
             INSERT INTO model_usage (session_id, model, day, input_tokens, turns)
             VALUES ('s', 'claude-haiku-5-5', '2026-01-01', 120000, 2),
                    ('s', 'no-such-model', '2026-01-02', 5, 1);",
        )
        .unwrap();
        assert!(refresh_stale_pricing(&mut conn).unwrap().is_some());
        let costs: Vec<f64> = conn
            .prepare("SELECT estimated_cost_usd FROM model_usage ORDER BY day")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        // $0.10 per million below 100K tokens, and the cost the agent recorded.
        assert!((costs[0] - 0.012).abs() < 1e-12, "{costs:?}");
        assert_eq!(costs[1], 0.75);
        assert!(refresh_stale_pricing(&mut conn).unwrap().is_none());
    }

    fn assert_eq_rows(summary: &PricingRecomputeSummary) {
        assert_eq!(summary.rows_scanned, 2);
        assert_eq!(summary.unknown_model_rows, 1);
        assert_eq!(summary.priced_rows, 1);
    }
}
