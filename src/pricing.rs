use anyhow::Result;
use rusqlite::{params, Connection};
use serde::Serialize;

pub const PRICING_SOURCE: &str = "palinex_static_list_price";
pub const PRICING_VERSION: &str = "2026-12-16.1";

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
    let m = model.trim().to_lowercase();
    if m.is_empty()
        || m == "unknown"
        || m == "default"
        || m == "<synthetic>"
        || m.starts_with("unknown")
    {
        return unknown_estimate();
    }
    if m.contains("gemini") {
        let (in_r, out_r, cache_r, rule) = if m.contains("gemini-4") || m.contains("gemini 4") {
            if m.contains("flash") {
                (0.25, 1.0, 0.06, "gemini_4_flash")
            } else if m.contains("pro") || m.contains("neon") || m.contains("hydrogen") {
                (2.5, 12.0, 0.6, "gemini_4_pro")
            } else {
                (1.25, 6.0, 0.3, "gemini_4_other")
            }
        } else if m.contains("gemini-3") || m.contains("gemini 3") {
            if m.contains("flash") {
                (0.15, 0.6, 0.04, "gemini_3_flash")
            } else if m.contains("pro") || m.contains("neon") || m.contains("hydrogen") {
                (1.25, 10.0, 0.3125, "gemini_3_pro")
            } else {
                (0.75, 3.0, 0.18, "gemini_3_other")
            }
        } else if m.contains("gemini-2.5") || m.contains("gemini 2.5") {
            if m.contains("flash") {
                (0.15, 0.6, 0.0375, "gemini_2_5_flash")
            } else if m.contains("pro") {
                (1.25, 10.0, 0.3125, "gemini_2_5_pro")
            } else {
                (0.5, 2.0, 0.1, "gemini_2_5_other")
            }
        } else if m.contains("pro") || m.contains("neon") || m.contains("hydrogen") {
            (1.25, 10.0, 0.3125, "gemini_pro_family")
        } else if m.contains("flash") {
            (0.15, 0.6, 0.0375, "gemini_flash_family")
        } else {
            (0.5, 2.0, 0.1, "gemini_family")
        };
        return known_estimate(
            model,
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_write_tokens,
            in_r,
            out_r,
            cache_r,
            rule,
        );
    }
    let rules: [(&str, f64, f64, f64, &'static str); 17] = [
        ("fable", 10.0, 50.0, 1.0, "claude_fable"),
        ("opus", 15.0, 75.0, 1.5, "claude_opus"),
        ("sonnet", 3.0, 15.0, 0.3, "claude_sonnet"),
        ("haiku", 0.8, 4.0, 0.08, "claude_haiku"),
        ("claude", 3.0, 15.0, 0.3, "claude_family"),
        ("gpt-6", 3.0, 12.0, 0.3, "openai_gpt6"),
        ("gpt-5", 2.5, 10.0, 0.25, "openai_gpt5"),
        ("codex", 2.5, 10.0, 0.25, "openai_codex"),
        ("gpt-4", 2.5, 10.0, 0.25, "openai_gpt4"),
        ("o4", 2.5, 10.0, 0.25, "openai_o4"),
        ("o3", 2.5, 10.0, 0.25, "openai_o3"),
        ("o1", 2.5, 10.0, 0.25, "openai_o1"),
        ("mistral", 0.5, 1.5, 0.05, "mistral"),
        ("kimi", 0.6, 2.4, 0.06, "kimi"),
        ("minimax", 0.6, 2.4, 0.06, "minimax"),
        ("openrouter", 0.6, 2.4, 0.06, "openrouter"),
        ("deepseek", 0.4, 1.2, 0.05, "deepseek"),
    ];
    for (needle, in_r, out_r, cache_r, rule) in rules {
        if m.contains(needle) {
            return known_estimate(
                model,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                in_r,
                out_r,
                cache_r,
                rule,
            );
        }
    }
    for (needle, rule) in [
        ("qwen", "qwen"),
        ("llama", "llama"),
        ("glm", "glm"),
        ("space-bunny", "space_bunny"),
        ("muse", "muse"),
        ("beam", "beam"),
        ("auto", "auto"),
    ] {
        if m.contains(needle) {
            return known_estimate(
                model,
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens,
                0.4,
                1.2,
                0.05,
                rule,
            );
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

pub fn recompute_pricing(conn: &mut Connection) -> Result<PricingRecomputeSummary> {
    type UsageRow = (i64, String, String, i64, i64, i64, i64, f64);
    let rows: Vec<UsageRow> = {
        let mut stmt = conn.prepare(
            "SELECT id, session_id, model, input_tokens, output_tokens,
                    cache_read_tokens, cache_write_tokens, estimated_cost_usd
             FROM model_usage",
        )?;
        let collected = stmt
            .query_map([], |r| {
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
    let tx = conn.transaction()?;
    for (id, _sid, model, in_tok, out_tok, cache_r, cache_w, existing) in rows {
        let estimate = estimate_cost_usd(&model, in_tok, out_tok, cache_r, cache_w);
        let corrected = estimate.cost_usd.unwrap_or(0.0);
        summary.existing_total_cost_usd += existing;
        summary.corrected_total_cost_usd += corrected;
        if estimate.cost_usd.is_some() {
            summary.priced_rows += 1;
        } else {
            summary.unknown_model_rows += 1;
        }
        let changed = (existing - corrected).abs() > 1e-12;
        if changed {
            summary.rows_updated += 1;
        }
        tx.execute(
            "UPDATE model_usage
             SET estimated_cost_usd = ?1, pricing_source = ?2, pricing_version = ?3,
                 pricing_status = ?4, pricing_coverage = ?5
             WHERE id = ?6",
            params![
                corrected,
                estimate.pricing_source,
                estimate.pricing_version,
                estimate.pricing_status,
                estimate.pricing_coverage,
                id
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
                COALESCE(SUM(estimated_cost_usd),0.0)
         FROM model_usage
         GROUP BY model
         ORDER BY COALESCE(SUM(input_tokens + output_tokens + cache_read_tokens + cache_write_tokens),0) DESC, model ASC",
    )?;
    let mut rows = stmt.query([])?;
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
        let estimate = estimate_cost_usd(&model, in_tok, out_tok, cache_r, cache_w);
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
        pricing_source: PRICING_SOURCE.to_string(),
        pricing_version: PRICING_VERSION.to_string(),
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
    use crate::adapters::test_support::memory_db;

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

    fn assert_eq_rows(summary: &PricingRecomputeSummary) {
        assert_eq!(summary.rows_scanned, 2);
        assert_eq!(summary.unknown_model_rows, 1);
        assert_eq!(summary.priced_rows, 1);
    }
}
