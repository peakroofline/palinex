use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::tasks::sha256_hex;

use super::schema::SemanticTaskResult;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedSemanticEntry {
    pub cache_key: String,
    pub task_key: String,
    pub evidence_hash: String,
    pub prompt_version: String,
    pub schema_version: String,
    pub model: String,
    pub redaction_version: String,
    pub config_hash: String,
    pub result: SemanticTaskResult,
    pub cached_at: String,
}

/// Composite cache key covering evidence content hash, prompt version, schema
/// version, model identifier, redaction version and analysis configuration.
pub fn compute_cache_key(
    evidence_hash: &str,
    prompt_version: &str,
    schema_version: &str,
    model: &str,
    redaction_version: &str,
    config_hash: &str,
) -> String {
    let material = format!(
        "evidence_hash={evidence_hash}|prompt_version={prompt_version}|schema_version={schema_version}|model={model}|redaction_version={redaction_version}|config_hash={config_hash}"
    );
    sha256_hex(&material)
}

pub fn get_cached_result(
    conn: &Connection,
    cache_key: &str,
) -> Result<Option<CachedSemanticEntry>> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT result_json FROM analysis_cache WHERE content_hash = ?1",
            params![cache_key],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = raw else {
        return Ok(None);
    };
    match serde_json::from_str::<CachedSemanticEntry>(&raw) {
        Ok(entry) if entry.cache_key == cache_key => Ok(Some(entry)),
        _ => Ok(None),
    }
}

pub fn put_cached_result(conn: &Connection, entry: &CachedSemanticEntry) -> Result<()> {
    let result_json = serde_json::to_string(entry)?;
    conn.execute(
        "INSERT INTO analysis_cache (content_hash, prompt_version, model, result_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT(content_hash) DO UPDATE SET
            prompt_version = excluded.prompt_version,
            model = excluded.model,
            result_json = excluded.result_json,
            created_at = excluded.created_at",
        params![
            entry.cache_key,
            entry.prompt_version,
            entry.model,
            result_json,
            Utc::now().to_rfc3339()
        ],
    )?;
    Ok(())
}

/// Delete a cached analysis result by its composite cache key.
#[allow(dead_code)] // cache management helper kept for future manual invalidation flows
pub fn delete_cached_result(conn: &Connection, cache_key: &str) -> Result<usize> {
    Ok(conn.execute(
        "DELETE FROM analysis_cache WHERE content_hash = ?1",
        params![cache_key],
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_key_changes_with_any_relevant_component() {
        let base = compute_cache_key("ev", "p1", "s1", "m1", "r1", "c1");
        assert_ne!(base, compute_cache_key("ev2", "p1", "s1", "m1", "r1", "c1"));
        assert_ne!(base, compute_cache_key("ev", "p2", "s1", "m1", "r1", "c1"));
        assert_ne!(base, compute_cache_key("ev", "p1", "s2", "m1", "r1", "c1"));
        assert_ne!(base, compute_cache_key("ev", "p1", "s1", "m2", "r1", "c1"));
        assert_ne!(base, compute_cache_key("ev", "p1", "s1", "m1", "r2", "c1"));
        assert_ne!(base, compute_cache_key("ev", "p1", "s1", "m1", "r1", "c2"));
        assert_eq!(base, compute_cache_key("ev", "p1", "s1", "m1", "r1", "c1"));
    }
}
