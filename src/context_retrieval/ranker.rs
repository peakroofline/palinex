//! Explicit weighted ranking for retrieved context items.
//!
//! Every score is the sum of named, inspectable contributions recorded in
//! `ranking_reasons`. No model, no embeddings, no hidden heuristics:
//! lexical overlap (IDF-weighted), exact symbol/path matches, confirmed
//! outcomes, recency, repeated independent sessions, and disk availability
//! raise an item; duplicates, stale references, generic assistant prose,
//! unverified assistant claims, and unrelated same-repository work lower it.
//! Authoritative user constraints and independently confirmed project-wide
//! environment prerequisites receive a score floor so they are preserved
//! even when lexically unrelated to the task.

use std::collections::{BTreeMap, HashSet};

use chrono::{DateTime, Utc};

use super::query::{normalize_path_key, stem, tokenize, ContextItem, QueryTerms};

const OVERLAP_CAP: f64 = 3.0;
const EXACT_CAP: f64 = 2.4;
const PATH_CAP: f64 = 2.4;
const AUTHORITATIVE_FLOOR: f64 = 1.5;

fn base_weight(kind: &str) -> f64 {
    match kind {
        "verified_command" => 1.0,
        "constraint" => 0.9,
        "environment_prerequisite" => 0.9,
        "file_activity" => 0.8,
        "task_objective" => 0.75,
        "project_memory" => 0.75,
        "error_recovery" => 0.75,
        "instruction_file" => 0.7,
        "recurring_error" => 0.65,
        "event_evidence" => 0.6,
        "unresolved_work" => 0.6,
        "failed_command" => 0.55,
        "recent_change" => 0.55,
        "observed_command" => 0.45,
        "assistant_note" => 0.25,
        _ => 0.5,
    }
}

fn parse_ts(raw: &str) -> Option<DateTime<Utc>> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Some(dt.with_timezone(&Utc));
    }
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S") {
        return Some(naive.and_utc());
    }
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S") {
        return Some(naive.and_utc());
    }
    if let Ok(date) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        if let Some(naive) = date.and_hms_opt(0, 0, 0) {
            return Some(naive.and_utc());
        }
    }
    None
}

fn item_token_set(item: &ContextItem) -> HashSet<String> {
    let text = format!("{} {} {}", item.title, item.content, item.paths.join(" "));
    // Placeholders such as [REDACTED_PATH_4] are not evidence about redaction.
    let mut clean = String::with_capacity(text.len());
    let mut rest = text.as_str();
    while let Some(start) = rest.find("[REDACTED_") {
        clean.push_str(&rest[..start]);
        clean.push(' ');
        rest = rest[start..]
            .find(']')
            .map_or("", |end| &rest[start + end + 1..]);
    }
    clean.push_str(rest);
    let mut set: HashSet<String> = tokenize(&clean).into_iter().collect();
    let stems: Vec<String> = set.iter().map(|t| stem(t)).collect();
    set.extend(stems);
    set
}

fn path_overlaps(query_key: &str, item_key: &str) -> bool {
    if query_key.is_empty() || item_key.is_empty() {
        return false;
    }
    if query_key == item_key {
        return true;
    }
    let q_with_slash = format!("{query_key}/");
    let i_with_slash = format!("{item_key}/");
    item_key.starts_with(&q_with_slash)
        || query_key.starts_with(&i_with_slash)
        || item_key.ends_with(&format!("/{query_key}"))
        || query_key.ends_with(&format!("/{item_key}"))
}

fn looks_like_assistant_claim(content: &str) -> bool {
    let lower = content.to_ascii_lowercase();
    [
        "i will",
        "i'll",
        "we will",
        "will update",
        "will add",
        "will fix",
        "will change",
        "plan to",
        "going to",
        "propose",
        "suggest",
        "should update",
        "could update",
        "intend to",
        "next step",
        "todo:",
        "let me ",
    ]
    .iter()
    .any(|cue| lower.contains(cue))
}

/// Rank items in place (best first) and attach human-readable reasons.
pub(crate) fn rank_items(
    items: &mut [ContextItem],
    query_terms: &QueryTerms,
    source_session: Option<&str>,
    now_ts: i64,
) {
    if items.is_empty() {
        return;
    }
    let total = items.len() as f64;

    // Pass 1: token sets and document frequency for IDF weighting.
    let token_sets: Vec<HashSet<String>> = items.iter().map(item_token_set).collect();
    let mut df: BTreeMap<String, usize> = BTreeMap::new();
    for set in &token_sets {
        for term in set {
            *df.entry(term.clone()).or_insert(0) += 1;
        }
    }

    // Pass 2: score each item with explicit reasons.
    for (item, tokens) in items.iter_mut().zip(token_sets.iter()) {
        let mut reasons: Vec<String> = Vec::new();
        let mut score = base_weight(&item.kind);
        reasons.push(format!("base weight {} ({})", score, item.kind));

        // 1. Task term overlap (IDF-weighted).
        let mut matched: Vec<&String> = Vec::new();
        let mut overlap_raw = 0.0_f64;
        let mut seen_stems: HashSet<String> = HashSet::new();
        for term in &query_terms.terms {
            let root = stem(term);
            if tokens.contains(&root) && seen_stems.insert(root.clone()) {
                let doc_freq = df.get(&root).copied().unwrap_or(1).max(1) as f64;
                let idf = (1.0 + total / doc_freq).ln();
                overlap_raw += idf;
                matched.push(term);
            }
        }
        let overlap = overlap_raw.min(OVERLAP_CAP);
        if overlap > 0.0 {
            score += overlap;
            let shown: Vec<&str> = matched.iter().take(6).map(|s| s.as_str()).collect();
            reasons.push(format!(
                "task term overlap: {} (idf {:.2})",
                shown.join(", "),
                overlap_raw
            ));
        }

        // 1b. Task terms in defined names and recorded edits. Finds the right
        // file even when its name says nothing about the task.
        if item.content_match >= 0.25 {
            score += 4.0 * item.content_match;
            reasons.push(format!(
                "file covers {:.0}% of the task by name, definitions and edits",
                item.content_match * 100.0
            ));
        }

        // 2. Exact symbol / identifier matches.
        let mut exact_hits: Vec<String> = Vec::new();
        for sym in &query_terms.exact_symbols {
            if tokens.contains(sym) && !exact_hits.contains(sym) {
                exact_hits.push(sym.clone());
            }
        }
        exact_hits.sort();
        if !exact_hits.is_empty() {
            let bonus = (exact_hits.len() as f64 * 1.2).min(EXACT_CAP);
            score += bonus;
            let shown: Vec<&str> = exact_hits.iter().take(4).map(|s| s.as_str()).collect();
            reasons.push(format!("exact symbol match: {}", shown.join(", ")));
        }

        // 3. File overlap with requested paths.
        let mut path_hits: Vec<String> = Vec::new();
        if !query_terms.path_keys.is_empty() {
            for item_path in &item.paths {
                let item_key = normalize_path_key(item_path);
                for q in &query_terms.path_keys {
                    if path_overlaps(q, &item_key) && !path_hits.contains(q) {
                        path_hits.push(q.clone());
                    }
                }
            }
        }
        if !path_hits.is_empty() {
            let bonus = (path_hits.len() as f64 * 1.2).min(PATH_CAP);
            score += bonus;
            reasons.push(format!("path overlap: {}", path_hits.join(", ")));
        }

        // 4. Confirmed outcomes (confirmed_success > observed only).
        match item.outcome.as_deref() {
            Some("confirmed_success") => {
                score += 0.7;
                reasons.push(format!(
                    "confirmed success ({} session(s))",
                    item.session_count.max(1)
                ));
            }
            Some("observed") => {
                reasons.push("outcome observed only: unconfirmed, not verified".to_string());
            }
            Some("confirmed_failure") => {
                reasons.push("confirmed failure recorded".to_string());
            }
            _ => {}
        }

        // 5. Recency.
        if let Some(ts) = item.timestamp.as_deref().and_then(parse_ts) {
            let age_secs = now_ts - ts.timestamp();
            if age_secs >= 0 {
                if age_secs <= 7 * 86_400 {
                    score += 0.4;
                    reasons.push("recent evidence (within 7 days)".to_string());
                } else if age_secs <= 30 * 86_400 {
                    score += 0.2;
                    reasons.push("recent evidence (within 30 days)".to_string());
                } else if age_secs <= 90 * 86_400 {
                    score += 0.1;
                    reasons.push("evidence from the last 90 days".to_string());
                }
            }
        }

        // 6. Repeated occurrence across independent sessions.
        if item.session_count >= 2 {
            let bonus = 0.4 + 0.1 * ((item.session_count - 2).min(3) as f64);
            score += bonus;
            reasons.push(format!(
                "repeated across {} independent sessions",
                item.session_count
            ));
        }

        // 7. Current file availability on disk.
        match item.available_on_disk {
            Some(true) => {
                if item.stale {
                    score -= 0.2;
                    reasons.push(
                        "stale: file changed on disk after the recorded evidence".to_string(),
                    );
                } else {
                    score += 0.25;
                    reasons.push("file exists on disk (checked against project root)".to_string());
                }
            }
            Some(false) => {
                score -= 0.6;
                reasons.push("stale reference: file missing on disk".to_string());
            }
            None => {}
        }

        // 8. Source session boost.
        if let (Some(src), Some(sid)) = (source_session, item.session_id.as_deref()) {
            if src == sid {
                score += 0.4;
                reasons.push("from the source session".to_string());
            }
        }

        // 9. Penalties: generic assistant explanations and unverified claims.
        if item.kind == "assistant_note" {
            reasons.push("unverified assistant note: not independent verification".to_string());
            if looks_like_assistant_claim(&item.content) {
                score *= 0.6;
                reasons.push("penalty: unverified assistant claim".to_string());
            }
            if exact_hits.is_empty() && overlap < 0.5 {
                score *= 0.25;
                reasons.push(
                    "penalty: generic assistant explanation without technical detail".to_string(),
                );
            }
        }

        // 10. Unrelated same-repository work penalty.
        let task_related = overlap > 0.0
            || item.content_match >= 0.25
            || !exact_hits.is_empty()
            || !path_hits.is_empty();
        if !task_related
            && !item.authoritative
            && item.kind != "instruction_file"
            && item.kind != "environment_prerequisite"
        {
            score *= 0.35;
            reasons.push("penalty: low lexical similarity to task".to_string());
        }

        // 11. Authoritative floor: constraints and independently confirmed
        // project-wide environment prerequisites are preserved.
        if item.kind == "environment_prerequisite" {
            // Environment prerequisites always keep the authoritative floor
            // and stay slightly above the generic constraint floor when
            // authoritative, so noisy assistant notes and generic
            // constraints never outrank them.
            let floor = if item.authoritative {
                AUTHORITATIVE_FLOOR + 0.1
            } else {
                AUTHORITATIVE_FLOOR
            };
            if score < floor {
                score = floor;
            }
            reasons.push(
                "project-wide environment prerequisite: independently confirmed across sessions"
                    .to_string(),
            );
        } else if item.authoritative {
            if score < AUTHORITATIVE_FLOOR {
                score = AUTHORITATIVE_FLOOR;
            }
            if item.kind == "constraint" {
                reasons.push(
                    "authoritative user constraint: preserved regardless of task similarity"
                        .to_string(),
                );
            }
        }

        item.score = (score.max(0.0) * 1000.0).round() / 1000.0;
        item.ranking_reasons = reasons;
    }

    items.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.kind.cmp(&b.kind))
            .then_with(|| a.content.cmp(&b.content))
    });
}
