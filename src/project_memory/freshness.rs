//! Freshness checks, conflict resolution, and user-state preservation for
//! durable project memory.

use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::time::UNIX_EPOCH;

use super::extractor::significant_tokens;
use super::schema::{is_absolute_or_machine_path, sha256_hex, FreshnessState};

#[derive(Debug, Default, Clone)]
pub struct FreshnessOutcome {
    pub superseded: usize,
    pub stale: usize,
    pub uncertain: usize,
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

fn ts_sort_key(ts: Option<&str>) -> i64 {
    ts.and_then(parse_ts)
        .map(|d| d.timestamp())
        .unwrap_or(i64::MIN)
}

pub fn preferences_conflict(older_normalized: &str, newer_normalized: &str) -> bool {
    let older = older_normalized.to_lowercase();
    let newer = newer_normalized.to_lowercase();
    if older == newer || older.trim().is_empty() || newer.trim().is_empty() {
        return false;
    }
    let correction_cue = [
        "instead",
        "not ",
        "never",
        "don't",
        "do not",
        "no longer",
        "actually",
        "wrong",
        "stop ",
        "avoid",
    ]
    .iter()
    .any(|cue| newer.contains(cue));
    if !correction_cue {
        return false;
    }
    let older_tokens = significant_tokens(&older);
    let newer_tokens = significant_tokens(&newer);
    if older_tokens.iter().any(|t| newer_tokens.contains(t)) {
        return true;
    }
    if let Some(pos) = newer.find("instead of") {
        let tail = newer[pos + "instead of".len()..].trim();
        let tail_tokens: Vec<&str> = tail.split_whitespace().take(4).collect();
        if !tail_tokens.is_empty() && tail_tokens.iter().any(|t| older.contains(t)) {
            return true;
        }
    }
    false
}

fn resolve_conflicting_preferences(
    conn: &Connection,
    canonical_project_id: i64,
    now: &str,
) -> Result<usize> {
    resolve_preference_conflicts(conn, canonical_project_id, now)
}

fn resolve_preference_conflicts(
    conn: &Connection,
    canonical_project_id: i64,
    now: &str,
) -> Result<usize> {
    let mut stmt = conn.prepare(
        "SELECT id, knowledge_key, normalized_content, last_observed_at
         FROM project_memory
         WHERE canonical_project_id = ?1
           AND kind = 'user_preference'
           AND freshness_state NOT IN ('superseded', 'rejected')
           AND user_confirmation_state != 'confirmed'",
    )?;
    let rows = stmt.query_map(params![canonical_project_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
        ))
    })?;
    let mut records: Vec<(i64, String, String, Option<String>)> = Vec::new();
    for row in rows {
        records.push(row?);
    }
    records.sort_by(|a, b| {
        ts_sort_key(a.3.as_deref())
            .cmp(&ts_sort_key(b.3.as_deref()))
            .then_with(|| a.0.cmp(&b.0))
    });
    let mut superseded = 0usize;
    let mut already_superseded: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    for newer_idx in 1..records.len() {
        let (_, newer_key, newer_content, newer_ts) = &records[newer_idx];
        for older_idx in 0..newer_idx {
            if already_superseded.contains(&records[older_idx].0) {
                continue;
            }
            let (older_id, _, older_content, older_ts) = &records[older_idx];
            if ts_sort_key(older_ts.as_deref()) > ts_sort_key(newer_ts.as_deref()) {
                continue;
            }
            if preferences_conflict(older_content, newer_content) {
                let changed = conn.execute(
                    "UPDATE project_memory
                     SET freshness_state = 'superseded', superseded_by = ?2,
                         confidence = 'low', updated_at = ?3
                     WHERE id = ?1
                       AND user_confirmation_state != 'confirmed'
                       AND freshness_state != 'superseded'",
                    params![*older_id, newer_key.as_str(), now],
                )?;
                if changed > 0 {
                    superseded += 1;
                    already_superseded.insert(*older_id);
                }
            }
        }
    }
    Ok(superseded)
}

fn mark_stale_missing_files(
    conn: &Connection,
    canonical_project_id: i64,
    project_root: Option<&Path>,
    now: &str,
) -> Result<usize> {
    let Some(root) = project_root.filter(|root| !crate::wsl::asleep(root)) else {
        return Ok(0);
    };
    let mut stmt = conn.prepare(
        "SELECT id, relevant_paths_json
         FROM project_memory
         WHERE canonical_project_id = ?1
           AND freshness_state IN ('confirmed', 'observed', 'uncertain')
           AND user_confirmation_state != 'confirmed'",
    )?;
    let rows = stmt.query_map(params![canonical_project_id], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut records: Vec<(i64, String)> = Vec::new();
    for row in rows {
        records.push(row?);
    }
    let mut stale = 0usize;
    for (id, paths_json) in records {
        let paths: Vec<String> = serde_json::from_str(&paths_json).unwrap_or_default();
        if paths.is_empty() {
            continue;
        }
        let mut missing = false;
        for path in paths {
            let trimmed = path.trim();
            if trimmed.is_empty() || is_absolute_or_machine_path(trimmed) {
                continue;
            }
            let normalized = trimmed.replace('\\', "/");
            let candidate = root.join(normalized);
            if !candidate.exists() {
                missing = true;
                break;
            }
        }
        if missing {
            let changed = conn.execute(
                "UPDATE project_memory
                 SET freshness_state = 'stale', confidence = 'low', updated_at = ?2
                 WHERE id = ?1
                   AND freshness_state IN ('confirmed', 'observed', 'uncertain')
                   AND user_confirmation_state != 'confirmed'",
                params![id, now],
            )?;
            if changed > 0 {
                stale += 1;
            }
        }
    }
    Ok(stale)
}

fn manifest_fingerprint(root: &Path) -> Option<String> {
    let manifests = [
        "Cargo.toml",
        "package.json",
        "pyproject.toml",
        "requirements.txt",
        "go.mod",
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
        "CMakeLists.txt",
        "Makefile",
        "composer.json",
        "Gemfile",
    ];
    let mut parts: Vec<String> = Vec::new();
    for name in manifests {
        let path = root.join(name);
        if !path.is_file() {
            continue;
        }
        let meta = match std::fs::metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        let size = meta.len();
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or(0);
        parts.push(format!("{name}:{size}:{mtime}"));
    }
    if parts.is_empty() {
        return None;
    }
    parts.sort();
    Some(sha256_hex(&parts.join("|")))
}

fn mark_changed_manifests(
    conn: &Connection,
    canonical_project_id: i64,
    project_root: Option<&Path>,
    now: &str,
) -> Result<usize> {
    let Some(root) = project_root.filter(|root| !crate::wsl::asleep(root)) else {
        return Ok(0);
    };
    let Some(current) = manifest_fingerprint(root) else {
        return Ok(0);
    };
    let previous: Option<String> = conn
        .query_row(
            "SELECT meta_value FROM project_memory_meta
             WHERE canonical_project_id = ?1 AND meta_key = 'manifest_fingerprint'",
            params![canonical_project_id],
            |r| r.get(0),
        )
        .optional()?;
    let mut stale = 0usize;
    if let Some(prev) = previous.as_deref() {
        if prev != current.as_str() {
            stale = conn.execute(
                "UPDATE project_memory
                 SET freshness_state = 'stale', updated_at = ?2
                 WHERE canonical_project_id = ?1
                   AND kind IN ('build_command', 'test_command', 'lint_command',
                                'verification_recipe', 'setup_prerequisite',
                                'environment_requirement')
                   AND freshness_state IN ('confirmed', 'observed')
                   AND user_confirmation_state != 'confirmed'",
                params![canonical_project_id, now],
            )?;
        }
    }
    conn.execute(
        "INSERT INTO project_memory_meta (canonical_project_id, meta_key, meta_value, updated_at)
         VALUES (?1, 'manifest_fingerprint', ?2, ?3)
         ON CONFLICT(canonical_project_id, meta_key) DO UPDATE SET
            meta_value = excluded.meta_value,
            updated_at = excluded.updated_at",
        params![canonical_project_id, current, now],
    )?;
    Ok(stale)
}

fn downgrade_recent_failures(
    conn: &Connection,
    canonical_project_id: i64,
    now: &str,
) -> Result<(usize, usize)> {
    let mut stmt = conn.prepare(
        "SELECT id, freshness_state
         FROM project_memory
         WHERE canonical_project_id = ?1
           AND kind IN ('build_command', 'test_command', 'lint_command',
                        'verification_recipe', 'setup_prerequisite',
                        'environment_requirement')
           AND freshness_state IN ('confirmed', 'observed', 'uncertain', 'stale')
           AND user_confirmation_state != 'confirmed'",
    )?;
    let rows = stmt.query_map(params![canonical_project_id], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut records: Vec<(i64, String)> = Vec::new();
    for row in rows {
        records.push(row?);
    }
    let mut stale = 0usize;
    let mut uncertain = 0usize;
    for (id, state) in records {
        let mut outcome_stmt = conn.prepare(
            "SELECT outcome FROM project_memory_evidence
             WHERE memory_id = ?1 ORDER BY id ASC",
        )?;
        let outcomes: Vec<String> = outcome_stmt
            .query_map(params![id], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut trailing_failures = 0usize;
        for outcome in outcomes.iter().rev() {
            match outcome.as_str() {
                "confirmed_failure" => trailing_failures += 1,
                "confirmed_success" => break,
                _ => break,
            }
        }
        if trailing_failures == 0 {
            continue;
        }
        let (new_state, is_stale) = if trailing_failures >= 2 {
            (FreshnessState::Stale, true)
        } else {
            (FreshnessState::Uncertain, false)
        };
        if state.as_str() != new_state.as_str() {
            let changed = conn.execute(
                "UPDATE project_memory
                 SET freshness_state = ?2, confidence = 'low', updated_at = ?3
                 WHERE id = ?1
                   AND user_confirmation_state != 'confirmed'",
                params![id, new_state.as_str(), now],
            )?;
            if changed > 0 {
                if is_stale {
                    stale += 1;
                } else {
                    uncertain += 1;
                }
            }
        }
    }
    Ok((stale, uncertain))
}

fn enforce_user_states(conn: &Connection, canonical_project_id: i64, now: &str) -> Result<()> {
    conn.execute(
        "UPDATE project_memory
         SET freshness_state = 'rejected', updated_at = ?2
         WHERE canonical_project_id = ?1
           AND user_confirmation_state = 'rejected'
           AND freshness_state != 'rejected'",
        params![canonical_project_id, now],
    )?;
    conn.execute(
        "UPDATE project_memory
         SET freshness_state = 'confirmed', confidence = 'high', updated_at = ?2
         WHERE canonical_project_id = ?1
           AND user_confirmation_state = 'confirmed'
           AND freshness_state != 'confirmed'",
        params![canonical_project_id, now],
    )?;
    Ok(())
}

pub fn setup_instructions_conflict(older_normalized: &str, newer_normalized: &str) -> bool {
    let generic: std::collections::BTreeSet<&str> = [
        "call",
        "source",
        "activate",
        "install",
        "export",
        "set",
        "path",
        "bat",
        "cmd",
        "sh",
        "ps1",
        "exe",
        "run",
        "env",
        "environment",
        "prerequisite",
        "setup",
        "project",
        "files",
        "program",
        "programs",
        "local",
        "bin",
        "scripts",
        "script",
        "use",
        "using",
        "default",
        "toolchain",
        "toolchains",
        "the",
        "for",
        "and",
    ]
    .into_iter()
    .collect();
    let normalize_token = |token: &String| -> String {
        let trimmed = token.trim_end_matches(|c: char| c.is_ascii_digit());
        trimmed.to_string()
    };
    let older: std::collections::BTreeSet<String> = significant_tokens(older_normalized)
        .into_iter()
        .map(|t| normalize_token(&t))
        .filter(|t| t.len() >= 3 && !generic.contains(t.as_str()))
        .collect();
    let newer: std::collections::BTreeSet<String> = significant_tokens(newer_normalized)
        .into_iter()
        .map(|t| normalize_token(&t))
        .filter(|t| t.len() >= 3 && !generic.contains(t.as_str()))
        .collect();
    older.iter().any(|t| newer.contains(t))
}

fn resolve_superseded_setup_instructions(
    conn: &Connection,
    canonical_project_id: i64,
    now: &str,
) -> Result<usize> {
    let mut stmt = conn.prepare(
        "SELECT id, knowledge_key, normalized_content, last_observed_at
         FROM project_memory
         WHERE canonical_project_id = ?1
           AND kind IN ('setup_prerequisite', 'environment_requirement')
           AND freshness_state NOT IN ('superseded', 'rejected')
           AND user_confirmation_state != 'confirmed'",
    )?;
    let rows = stmt.query_map(params![canonical_project_id], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, Option<String>>(3)?,
        ))
    })?;
    let mut records: Vec<(i64, String, String, Option<String>)> = Vec::new();
    for row in rows {
        records.push(row?);
    }
    records.sort_by(|a, b| {
        ts_sort_key(a.3.as_deref())
            .cmp(&ts_sort_key(b.3.as_deref()))
            .then_with(|| a.0.cmp(&b.0))
    });
    let mut superseded = 0usize;
    let mut already_superseded: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    for newer_idx in 1..records.len() {
        let (_, newer_key, newer_content, newer_ts) = &records[newer_idx];
        for older_idx in 0..newer_idx {
            if already_superseded.contains(&records[older_idx].0) {
                continue;
            }
            let (older_id, _, older_content, older_ts) = &records[older_idx];
            if ts_sort_key(older_ts.as_deref()) > ts_sort_key(newer_ts.as_deref()) {
                continue;
            }
            if setup_instructions_conflict(older_content, newer_content) {
                let changed = conn.execute(
                    "UPDATE project_memory
                     SET freshness_state = 'superseded', superseded_by = ?2,
                         confidence = 'low', updated_at = ?3
                     WHERE id = ?1
                       AND user_confirmation_state != 'confirmed'
                       AND freshness_state != 'superseded'",
                    params![*older_id, newer_key.as_str(), now],
                )?;
                if changed > 0 {
                    superseded += 1;
                    already_superseded.insert(*older_id);
                }
            }
        }
    }
    Ok(superseded)
}

pub(crate) fn apply_freshness_pass(
    conn: &Connection,
    canonical_project_id: i64,
    project_root: Option<&Path>,
    now: &str,
) -> Result<FreshnessOutcome> {
    let mut outcome = FreshnessOutcome::default();
    outcome.superseded += resolve_conflicting_preferences(conn, canonical_project_id, now)?;
    outcome.superseded += resolve_superseded_setup_instructions(conn, canonical_project_id, now)?;
    outcome.stale += mark_stale_missing_files(conn, canonical_project_id, project_root, now)?;
    outcome.stale += mark_changed_manifests(conn, canonical_project_id, project_root, now)?;
    let (stale, uncertain) = downgrade_recent_failures(conn, canonical_project_id, now)?;
    outcome.stale += stale;
    outcome.uncertain += uncertain;
    enforce_user_states(conn, canonical_project_id, now)?;
    Ok(outcome)
}
