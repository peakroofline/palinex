pub mod antigravity;
pub mod antigravity_usage;
pub mod claude;
pub mod claude_recovered;
pub mod codex;
pub mod codex_usage;
pub mod copilot_cli;
pub mod cursor;
pub mod deepseek_dsh;
pub mod gemini;
pub mod hermes;
pub mod mistral_vibe;
pub mod opencode;
pub mod pi;

use anyhow::{Context, Result};
use chrono::Utc;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use serde::Serialize;
use std::collections::HashMap;
use std::path::Path;
use std::time::UNIX_EPOCH;

use crate::config::AppConfig;
use crate::discovery::{
    discover_sources, normalize_project_root, upsert_project_for_cwd, upsert_sources,
};
use crate::pricing;
use crate::provenance;

pub const PARSER_VERSION: i64 = 5;
pub const MAX_EVENT_CONTENT_BYTES: usize = 32 * 1024;

/// Parser version recorded in `file_index` for a given source. All sources
/// currently share [`PARSER_VERSION`]; source-specific overrides can be added
/// here later without breaking existing callers.
pub fn source_parser_version(source_name: &str) -> i64 {
    match source_name {
        // 7: a response copied into a resumed session is counted once; Cursor
        // bubbles read ISO dates and ignore monotonic timing values.
        "claude_code" | "cursor" => 7,
        // 8: usage is read the way T3 Code reads it.
        "codex_cli" | "opencode" | "antigravity" | "gemini_cli" => 8,
        _ => PARSER_VERSION,
    }
}

#[derive(Debug, Default, Serialize)]
pub struct ScanSummary {
    pub sources_detected: usize,
    pub files_scanned: usize,
    pub files_skipped: usize,
    pub sessions_indexed: usize,
    pub events_indexed: usize,
    pub errors: Vec<String>,
    pub source_stats: Vec<SourceScanStat>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct SourceScanStat {
    pub source_name: String,
    pub sessions_indexed: usize,
    pub events_indexed: usize,
    pub files_scanned: usize,
    pub files_skipped: usize,
    pub duration_ms: u64,
}

/// UTF-8-safe truncation of event payloads before SQLite/FTS5 insertion.
pub fn truncate_event_content(s: &str) -> String {
    if s.len() <= MAX_EVENT_CONTENT_BYTES {
        return s.to_string();
    }
    let mut end = MAX_EVENT_CONTENT_BYTES;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + 16);
    out.push_str(&s[..end]);
    out.push_str("\n…[truncated]");
    out
}

#[derive(Debug, Clone)]
pub struct ParsedEvent {
    pub seq: i64,
    pub timestamp: Option<String>,
    pub role: String,
    pub event_type: String,
    pub model: Option<String>,
    pub content: String,
    pub tool_name: Option<String>,
    /// Source-provided (or structural same-object) identifier for a tool call.
    pub tool_call_id: Option<String>,
    /// Identifier of the tool call this result corresponds to, when known.
    pub tool_result_for: Option<String>,
    pub is_error: bool,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    /// Part of `cache_write_tokens` stored for one hour, which costs more.
    pub cache_write_1h_tokens: i64,
    /// Name to price this request under, when `model` is a variant of it.
    pub rate_model: Option<String>,
    /// Service speed, when it was not standard.
    pub speed: Option<String>,
    /// Cost recorded by the agent.
    pub reported_cost_usd: Option<f64>,
}

impl ParsedEvent {
    pub fn new(seq: i64, role: &str, event_type: &str, content: impl Into<String>) -> Self {
        Self {
            seq,
            timestamp: None,
            role: role.to_string(),
            event_type: event_type.to_string(),
            model: None,
            content: content.into(),
            tool_name: None,
            tool_call_id: None,
            tool_result_for: None,
            is_error: false,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cache_write_1h_tokens: 0,
            rate_model: None,
            speed: None,
            reported_cost_usd: None,
        }
    }

    pub fn has_tokens(&self) -> bool {
        self.input_tokens > 0
            || self.output_tokens > 0
            || self.cache_read_tokens > 0
            || self.cache_write_tokens > 0
    }
}

#[derive(Debug, Clone)]
pub struct ParsedSession {
    pub id: String,
    pub source_name: String,
    pub file_path: Option<String>,
    pub title: Option<String>,
    pub cwd: Option<String>,
    pub primary_model: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub events: Vec<ParsedEvent>,
}

impl ParsedSession {
    pub fn new(id: impl Into<String>, source_name: &str) -> Self {
        Self {
            id: id.into(),
            source_name: source_name.to_string(),
            file_path: None,
            title: None,
            cwd: None,
            primary_model: None,
            started_at: None,
            ended_at: None,
            events: Vec::new(),
        }
    }
}

pub fn run_full_scan(conn: &mut Connection, cfg: &AppConfig) -> Result<ScanSummary> {
    let result = scan_sources(conn, cfg);
    crate::wsl::scan_ended();
    result
}

fn scan_sources(conn: &mut Connection, cfg: &AppConfig) -> Result<ScanSummary> {
    let sources = discover_sources(cfg);
    upsert_sources(conn, &sources)?;

    let mut summary = ScanSummary {
        sources_detected: sources.iter().filter(|s| s.detected).count(),
        ..Default::default()
    };

    crate::wsl::remove_old_copies();
    for src in &sources {
        let switched_on: bool = conn
            .query_row(
                "SELECT enabled FROM sources WHERE name = ?1",
                params![src.name],
                |r| r.get::<_, i64>(0),
            )
            .is_ok_and(|enabled| enabled != 0);
        if !src.detected || !switched_on {
            continue;
        }
        let sessions_before = summary.sessions_indexed;
        let events_before = summary.events_indexed;
        let files_before = summary.files_scanned;
        let skipped_before = summary.files_skipped;
        let errors_before = summary.errors.len();
        let started = std::time::Instant::now();

        for root in &src.roots {
            if let Err(e) = index_folder(conn, &src.name, root, &mut summary) {
                summary.errors.push(format!("{}: {e}", src.name));
            }
        }
        let elapsed = started.elapsed();

        let stat = SourceScanStat {
            source_name: src.name.clone(),
            sessions_indexed: summary.sessions_indexed - sessions_before,
            events_indexed: summary.events_indexed - events_before,
            files_scanned: summary.files_scanned - files_before,
            files_skipped: summary.files_skipped - skipped_before,
            duration_ms: elapsed.as_millis() as u64,
        };
        println!(
            "[{}] {} sessions, {} events in {:.1}s ({} files scanned, {} skipped)",
            stat.source_name,
            stat.sessions_indexed,
            stat.events_indexed,
            elapsed.as_secs_f64(),
            stat.files_scanned,
            stat.files_skipped
        );
        summary.source_stats.push(stat);

        let now = Utc::now().to_rfc3339();
        conn.execute(
            "UPDATE sources SET last_scanned_at = ?2 WHERE name = ?1",
            params![src.name, now],
        )?;
        for message in summary.errors.iter().skip(errors_before) {
            let _ = conn.execute(
                "INSERT INTO scan_issues (source_name, message, created_at) VALUES (?1, ?2, ?3)",
                params![src.name, message, now],
            );
        }
    }

    let _ = conn.execute("DELETE FROM insight_findings", []);
    crate::database::normalize_legacy_epoch_timestamps(conn)?;
    // Pricing rules can change between scans; fix stored costs written under
    // older rules even when no source file changed.
    let _ = crate::pricing::refresh_stale_pricing(conn);
    crate::discovery::recompute_project_identities(conn)?;
    Ok(summary)
}

fn index_folder(
    conn: &mut Connection,
    source: &str,
    root: &Path,
    summary: &mut ScanSummary,
) -> Result<()> {
    match source {
        "claude_code" => {
            claude::index_claude_dir(conn, root, summary)?;
            claude_recovered::index_recovered_usage(conn, root, summary)
        }
        "codex_cli" => codex::index_codex_dir(conn, root, summary),
        "opencode" => opencode::index_opencode_dir(conn, root, summary),
        "gemini_cli" => gemini::index_gemini_dir(conn, root, summary),
        "antigravity" => antigravity::index_antigravity_dir(conn, root, summary),
        "pi" => pi::index_pi_dir(conn, root, summary),
        "deepseek_dsh" => deepseek_dsh::index_dsh_dir(conn, root, summary),
        "copilot_cli" => copilot_cli::index_copilot_dir(conn, root, summary),
        "hermes" => hermes::index_hermes_dir(conn, root, summary),
        "cursor" => cursor::index_cursor_dir(conn, root, summary),
        "mistral_vibe" => mistral_vibe::index_vibe_dir(conn, root, summary),
        _ => Ok(()),
    }
}

pub fn persist_parsed_session(
    conn: &mut Connection,
    session: ParsedSession,
    summary: &mut ScanSummary,
) -> Result<()> {
    if session.events.is_empty() {
        return Ok(());
    }

    let mut user_turns = 0i64;
    let mut assistant_turns = 0i64;
    let mut tool_call_count = 0i64;
    let mut correction_signals = 0i64;
    let mut error_signals = 0i64;
    let mut total_in = 0i64;
    let mut total_out = 0i64;
    let mut total_cache_r = 0i64;
    let mut total_cache_w = 0i64;
    let mut total_cost = 0.0f64;
    let mut started_at = session.started_at.clone();
    let mut ended_at = session.ended_at.clone();
    let mut primary_model = session
        .primary_model
        .as_deref()
        .and_then(normalize_model_name);
    let normalized_event_models: Vec<Option<String>> = session
        .events
        .iter()
        .map(|ev| ev.model.as_deref().and_then(normalize_model_name))
        .collect();
    // Input, output, cache read, cache write, turns, 1-hour cache write, cost, priced.
    type UsageRollup = (i64, i64, i64, i64, i64, i64, f64, bool);
    const NO_USAGE: UsageRollup = (0, 0, 0, 0, 0, 0, 0.0, false);
    let mut event_costs: Vec<Option<f64>> = vec![None; session.events.len()];
    let mut usage_by_model_day: HashMap<(String, String), UsageRollup> = HashMap::new();

    for (idx, ev) in session.events.iter().enumerate() {
        let is_assistant_turn =
            ev.role == "assistant" && (ev.event_type == "message" || ev.event_type == "tool_use");
        if ev.role == "user" && ev.event_type == "message" {
            user_turns += 1;
            if looks_like_user_correction(&ev.content) {
                correction_signals += 1;
            }
        }
        if is_assistant_turn {
            assistant_turns += 1;
        }
        if ev.event_type == "tool_use" {
            tool_call_count += 1;
        }
        if ev.is_error {
            error_signals += 1;
        }
        if let Some(ref ts) = ev.timestamp {
            if started_at.is_none() {
                started_at = Some(ts.clone());
            }
            ended_at = Some(ts.clone());
        }
        let ev_model = normalized_event_models.get(idx).and_then(|m| m.clone());
        if primary_model.is_none() {
            if let Some(ref m) = ev_model {
                primary_model = Some(m.clone());
            }
        }

        total_in += ev.input_tokens;
        total_out += ev.output_tokens;
        total_cache_r += ev.cache_read_tokens;
        total_cache_w += ev.cache_write_tokens;

        let has_tokens = ev.has_tokens();
        let model_for_usage = ev_model.clone().or_else(|| primary_model.clone());
        if has_tokens || (is_assistant_turn && model_for_usage.is_some()) {
            let model_name = model_for_usage.unwrap_or_else(|| "unknown".to_string());
            let day = valid_usage_day(ev.timestamp.as_deref())
                .or_else(|| valid_usage_day(started_at.as_deref()))
                .or_else(|| valid_usage_day(ended_at.as_deref()))
                .or_else(|| valid_usage_day(session.started_at.as_deref()))
                .or_else(|| valid_usage_day(session.ended_at.as_deref()));
            let cost = pricing::estimate_usage(&crate::rates::Usage {
                model: &model_name,
                rate_model: ev.rate_model.as_deref(),
                input: ev.input_tokens,
                output: ev.output_tokens,
                cache_read: ev.cache_read_tokens,
                cache_write: ev.cache_write_tokens,
                cache_write_1h: ev.cache_write_1h_tokens,
                speed: ev.speed.as_deref(),
                reported_cost: ev.reported_cost_usd,
            })
            .cost_usd;
            if has_tokens {
                event_costs[idx] = cost;
            }
            total_cost += cost.unwrap_or(0.0);
            if let Some(day) = day {
                let entry = usage_by_model_day
                    .entry((model_name, day))
                    .or_insert(NO_USAGE);
                entry.0 += ev.input_tokens;
                entry.1 += ev.output_tokens;
                entry.2 += ev.cache_read_tokens;
                entry.3 += ev.cache_write_tokens;
                entry.4 += 1;
                entry.5 += ev.cache_write_1h_tokens;
                entry.6 += cost.unwrap_or(0.0);
                entry.7 |= cost.is_some();
            }
        }
    }

    // Zero-token sessions still contribute a model row when a real model name is known.
    if total_in + total_out + total_cache_r + total_cache_w == 0 {
        if let Some(ref model) = primary_model {
            let session_day = valid_usage_day(started_at.as_deref())
                .or_else(|| valid_usage_day(ended_at.as_deref()))
                .or_else(|| valid_usage_day(session.started_at.as_deref()))
                .or_else(|| valid_usage_day(session.ended_at.as_deref()));
            if let Some(session_day) = session_day {
                let entry = usage_by_model_day
                    .entry((model.clone(), session_day))
                    .or_insert(NO_USAGE);
                entry.4 = entry.4.max(assistant_turns.max(1));
            }
        }
    }

    let explicit_cwd = session
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty());
    let log = session.file_path.as_deref().unwrap_or_default();
    let (resolved_cwd, project_provenance, project_confidence) = if let Some(cwd) = explicit_cwd {
        (
            Some(crate::wsl::windows_path(log, cwd).unwrap_or_else(|| cwd.to_string())),
            Some("explicit_cwd".to_string()),
            1.0f64,
        )
    } else if let Some((inferred, confidence)) = infer_cwd_from_events(&session.events, log) {
        (
            Some(inferred),
            Some("inferred_tool_paths".to_string()),
            confidence,
        )
    } else {
        (None, None, 0.0f64)
    };
    if let Some(cwd) = resolved_cwd.as_deref() {
        if crate::removed_projects::skip_session(conn, cwd, session.file_path.as_deref())? {
            return Ok(());
        }
    }
    let project_id = match resolved_cwd.as_deref() {
        Some(c) => upsert_project_for_cwd(conn, c)?,
        None => None,
    };

    let title = session
        .title
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| format!("Session {}", session.id));
    let model_value = primary_model
        .clone()
        .filter(|m| !m.trim().is_empty())
        .unwrap_or_else(|| "unknown".to_string());

    // Map explicit/structural tool-call identifiers to their tool_use event so
    // failed tool results can update the matching tool_calls row. Results with
    // no matching identifier are left unattributed.
    let mut tool_call_seq_by_id: HashMap<String, i64> = HashMap::new();
    for ev in &session.events {
        if ev.event_type == "tool_use" && ev.tool_name.is_some() {
            if let Some(ref id) = ev.tool_call_id {
                if !id.trim().is_empty() {
                    tool_call_seq_by_id.entry(id.clone()).or_insert(ev.seq);
                }
            }
        }
    }

    let tx = conn.transaction()?;
    tx.execute(
        "DELETE FROM events WHERE session_id = ?1",
        params![session.id],
    )?;
    tx.execute(
        "DELETE FROM tool_calls WHERE session_id = ?1",
        params![session.id],
    )?;
    tx.execute(
        "DELETE FROM model_usage WHERE session_id = ?1",
        params![session.id],
    )?;

    tx.execute(
        "INSERT INTO sessions (
            id, source_name, project_id, file_path, title, cwd, primary_model,
            started_at, ended_at, message_count, user_turns, assistant_turns,
            tool_call_count, input_tokens, output_tokens, cache_read_tokens,
            cache_write_tokens, estimated_cost_usd, correction_signals, error_signals,
            project_provenance, project_confidence
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7,
            ?8, ?9, ?10, ?11, ?12,
            ?13, ?14, ?15, ?16,
            ?17, ?18, ?19, ?20,
            ?21, ?22
         )
         ON CONFLICT(id) DO UPDATE SET
            source_name = excluded.source_name,
            project_id = excluded.project_id,
            file_path = excluded.file_path,
            title = excluded.title,
            cwd = excluded.cwd,
            primary_model = excluded.primary_model,
            started_at = excluded.started_at,
            ended_at = excluded.ended_at,
            message_count = excluded.message_count,
            user_turns = excluded.user_turns,
            assistant_turns = excluded.assistant_turns,
            tool_call_count = excluded.tool_call_count,
            input_tokens = excluded.input_tokens,
            output_tokens = excluded.output_tokens,
            cache_read_tokens = excluded.cache_read_tokens,
            cache_write_tokens = excluded.cache_write_tokens,
            estimated_cost_usd = excluded.estimated_cost_usd,
            correction_signals = excluded.correction_signals,
            error_signals = excluded.error_signals,
            project_provenance = excluded.project_provenance,
            project_confidence = excluded.project_confidence",
        params![
            session.id,
            session.source_name,
            project_id,
            session.file_path,
            title,
            resolved_cwd,
            model_value,
            started_at,
            ended_at,
            session
                .events
                .iter()
                .filter(|e| e.event_type != "usage")
                .count() as i64,
            user_turns,
            assistant_turns,
            tool_call_count,
            total_in,
            total_out,
            total_cache_r,
            total_cache_w,
            total_cost,
            correction_signals,
            error_signals,
            project_provenance,
            project_confidence
        ],
    )?;

    let mut event_ids: Vec<i64> = Vec::with_capacity(session.events.len());
    for (idx, ev) in session.events.iter().enumerate() {
        let bounded_content = truncate_event_content(&ev.content);
        let event_model = normalized_event_models.get(idx).and_then(|m| m.clone());
        tx.execute(
            "INSERT INTO events (
                session_id, seq, timestamp, role, event_type, model, content,
                tool_name, is_error, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                cache_write_1h_tokens, rate_model, speed, reported_cost_usd, cost_usd
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
            params![
                session.id,
                ev.seq,
                ev.timestamp,
                ev.role,
                ev.event_type,
                event_model,
                bounded_content,
                ev.tool_name,
                if ev.is_error { 1 } else { 0 },
                ev.input_tokens,
                ev.output_tokens,
                ev.cache_read_tokens,
                ev.cache_write_tokens,
                ev.cache_write_1h_tokens,
                ev.rate_model,
                ev.speed,
                ev.reported_cost_usd,
                event_costs[idx]
            ],
        )?;
        event_ids.push(tx.last_insert_rowid());
        if ev.event_type == "tool_use" {
            if let Some(ref tool) = ev.tool_name {
                tx.execute(
                    "INSERT INTO tool_calls (session_id, event_seq, tool_name, is_error, timestamp)
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        session.id,
                        ev.seq,
                        tool,
                        if ev.is_error { 1 } else { 0 },
                        ev.timestamp
                    ],
                )?;
            }
        }
    }

    for ev in &session.events {
        if ev.event_type == "tool_result" && ev.is_error {
            if let Some(ref id) = ev.tool_result_for {
                if let Some(call_seq) = tool_call_seq_by_id.get(id) {
                    tx.execute(
                        "UPDATE tool_calls SET is_error = 1
                         WHERE session_id = ?1 AND event_seq = ?2",
                        params![session.id, call_seq],
                    )?;
                }
            }
        }
    }

    for ((model, day), (in_t, out_t, cr, cw, turns, cw_1h, cost, priced)) in usage_by_model_day {
        tx.execute(
            "INSERT INTO model_usage (
                session_id, model, day, input_tokens, output_tokens, cache_read_tokens,
                cache_write_tokens, turns, estimated_cost_usd, pricing_source,
                pricing_version, pricing_status, pricing_coverage, cache_write_1h_tokens
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                session.id,
                model,
                day,
                in_t,
                out_t,
                cr,
                cw,
                turns,
                cost,
                pricing::USAGE_PRICING_SOURCE,
                pricing::usage_pricing_version(),
                pricing::usage_status(priced),
                if priced { 1.0 } else { 0.0 },
                cw_1h
            ],
        )?;
    }

    provenance::write_session_provenance(
        &tx,
        &session.id,
        &session.source_name,
        &session.events,
        &event_ids,
    )?;

    tx.commit()?;
    summary.sessions_indexed += 1;
    summary.events_indexed += session.events.len();
    Ok(())
}

/// A date that can label usage rows. Timestamps without a real date (or with a
/// legacy 1970 epoch date) are rejected so they never pollute daily analytics.
fn valid_usage_day(value: Option<&str>) -> Option<String> {
    let day = value?.trim().get(0..10)?;
    let bytes = day.as_bytes();
    let shaped = bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit());
    (shaped && day >= "2020-01-01").then(|| day.to_string())
}

pub fn file_needs_indexing(conn: &Connection, path: &Path) -> Result<(bool, i64, i64)> {
    let meta = std::fs::metadata(path)?;
    let size = meta.len() as i64;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let key = path.to_string_lossy().to_string();
    let needs = fingerprint_changed(conn, &key, size, mtime)?;
    Ok((needs, size, mtime))
}

pub fn fingerprint_changed(conn: &Connection, key: &str, size: i64, mtime: i64) -> Result<bool> {
    let existing: Option<(i64, i64, i64, String)> = conn
        .query_row(
            "SELECT file_size, last_modified, parser_version, COALESCE(source_name, '')
             FROM file_index WHERE file_path = ?1",
            params![key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;

    if let Some((old_size, old_mtime, old_ver, source_name)) = existing {
        if old_size == size && old_mtime == mtime && old_ver == source_parser_version(&source_name)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn mark_file_indexed(
    conn: &Connection,
    path: &Path,
    source_name: &str,
    size: i64,
    mtime: i64,
) -> Result<()> {
    let key = path.to_string_lossy().to_string();
    mark_fingerprint_indexed(conn, &key, source_name, size, mtime)
}

pub fn mark_fingerprint_indexed(
    conn: &Connection,
    key: &str,
    source_name: &str,
    size: i64,
    mtime: i64,
) -> Result<()> {
    mark_fingerprint_status(conn, key, source_name, size, mtime, "active")
}

pub fn mark_fingerprint_status(
    conn: &Connection,
    key: &str,
    source_name: &str,
    size: i64,
    mtime: i64,
    status: &str,
) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO file_index (file_path, source_name, file_size, last_modified, last_processed_offset, parser_version, status, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(file_path) DO UPDATE SET
           source_name = excluded.source_name,
           file_size = excluded.file_size,
           last_modified = excluded.last_modified,
           last_processed_offset = excluded.last_processed_offset,
           parser_version = excluded.parser_version,
           status = excluded.status,
           updated_at = excluded.updated_at",
        params![
            key,
            source_name,
            size,
            mtime,
            size,
            source_parser_version(source_name),
            status,
            now
        ],
    )?;
    Ok(())
}

/// Fingerprint a SQLite database including its WAL sidecar so live writes are noticed.
pub fn sqlite_fingerprint(db_path: &Path) -> (i64, i64) {
    let mut size = 0i64;
    let mut mtime = 0i64;
    for suffix in ["", "-wal"] {
        let p = if suffix.is_empty() {
            db_path.to_path_buf()
        } else {
            let mut os = db_path.as_os_str().to_os_string();
            os.push(suffix);
            std::path::PathBuf::from(os)
        };
        if let Ok(meta) = std::fs::metadata(&p) {
            size = size.saturating_add(meta.len() as i64);
            let m = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            if m > mtime {
                mtime = m;
            }
        }
    }
    (size, mtime)
}

pub fn open_external_sqlite_readonly(path: &Path) -> Result<Connection> {
    if let Some(copy) = crate::wsl::local_copy(path)? {
        // SQLite must write to the copy to add the changes from its `-wal` file.
        return Connection::open(&copy)
            .with_context(|| format!("failed to open a copy of {}", path.display()));
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(path, flags)
        .with_context(|| format!("failed to open sqlite read-only {}", path.display()))?;
    let _ = conn.busy_timeout(std::time::Duration::from_secs(2));
    Ok(conn)
}

pub fn table_exists(conn: &Connection, name: &str) -> Result<bool> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type IN ('table','view') AND name = ?1 LIMIT 1",
            params![name],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

pub fn table_columns(conn: &Connection, table: &str) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(&format!(
        "PRAGMA table_info(\"{}\")",
        table.replace('"', "")
    ))?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(cols)
}

pub fn list_user_tables(conn: &Connection) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name",
    )?;
    let names = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(names)
}

/// Normalize a raw model label. Handles whitespace, `<synthetic>`, and
/// JSON-object model strings such as OpenCode's `{"id":"..."}` values.
pub fn normalize_model_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("<synthetic>") {
        return None;
    }
    if trimmed.starts_with('{') && trimmed.ends_with('}') {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
            for key in ["id", "modelID", "model"] {
                if let Some(candidate) = value.get(key).and_then(|v| v.as_str()) {
                    let candidate = candidate.trim();
                    if !candidate.is_empty() && !candidate.eq_ignore_ascii_case("<synthetic>") {
                        return Some(candidate.to_string());
                    }
                }
            }
        }
    }
    Some(trimmed.to_string())
}

pub fn sql_text(row: &rusqlite::Row<'_>, names: &[&str]) -> Option<String> {
    for name in names {
        if let Ok(v) = row.get::<_, rusqlite::types::Value>(*name) {
            match v {
                rusqlite::types::Value::Text(s) if !s.is_empty() => return Some(s),
                rusqlite::types::Value::Integer(i) => return Some(i.to_string()),
                rusqlite::types::Value::Real(f) => return Some(f.to_string()),
                _ => {}
            }
        }
    }
    None
}

pub fn sql_i64(row: &rusqlite::Row<'_>, names: &[&str]) -> i64 {
    for name in names {
        if let Ok(v) = row.get::<_, rusqlite::types::Value>(*name) {
            match v {
                rusqlite::types::Value::Integer(i) => return i,
                rusqlite::types::Value::Real(f) => return f as i64,
                rusqlite::types::Value::Text(s) => {
                    if let Ok(i) = s.parse::<i64>() {
                        return i;
                    }
                }
                _ => {}
            }
        }
    }
    0
}

pub fn looks_like_user_correction(text: &str) -> bool {
    let lower = text.to_lowercase();
    let cues = [
        "no,",
        "not that",
        "that's wrong",
        "thats wrong",
        "you broke",
        "still failing",
        "doesn't work",
        "doesnt work",
        "wrong file",
        "stop creating",
        "revert",
        "try again",
    ];
    cues.iter().any(|c| lower.contains(c))
}

#[derive(Debug, Default, Serialize)]
pub struct AttributionSummary {
    pub scanned_sessions: usize,
    pub explicit: usize,
    pub inferred: usize,
    pub unresolved: usize,
    pub changed: usize,
}

fn collect_tool_paths(value: &serde_json::Value, out: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, val) in map {
                let lower = key.to_lowercase();
                if [
                    "path",
                    "file_path",
                    "filepath",
                    "target_file",
                    "targetfile",
                    "file",
                    "filename",
                    "cwd",
                    "directory",
                    "workspace",
                    "root",
                    "project_root",
                    "projectroot",
                ]
                .contains(&lower.as_str())
                {
                    if let Some(s) = val.as_str() {
                        out.push(s.to_string());
                    }
                }
                collect_tool_paths(val, out);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_tool_paths(item, out);
            }
        }
        _ => {}
    }
}

fn looks_absolute_path(raw: &str) -> bool {
    let s = raw.trim();
    if s.is_empty() {
        return false;
    }
    if s.starts_with('/') || s.starts_with("\\\\") || s.starts_with("//") {
        return true;
    }
    let bytes = s.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'/' || bytes[2] == b'\\')
}

fn is_edit_like_tool(name: &str) -> bool {
    let l = name.to_lowercase();
    [
        "edit", "write", "patch", "create", "apply", "replace", "save",
    ]
    .iter()
    .any(|k| l.contains(k))
}

/// Infer a project root from structured absolute paths in tool_use arguments.
/// This never inspects conversation prose and only returns evidence-backed roots.
/// `log` is the file that holds the events.
pub fn infer_cwd_from_events(events: &[ParsedEvent], log: &str) -> Option<(String, f64)> {
    let mut candidates: HashMap<String, (usize, usize)> = HashMap::new();
    for ev in events {
        if ev.event_type != "tool_use" {
            continue;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&ev.content) else {
            continue;
        };
        let mut paths = Vec::new();
        collect_tool_paths(&value, &mut paths);
        let edit_like = ev
            .tool_name
            .as_deref()
            .map(is_edit_like_tool)
            .unwrap_or(false);
        for raw in paths {
            if !looks_absolute_path(&raw) {
                continue;
            }
            let raw = crate::wsl::windows_path(log, &raw).unwrap_or(raw);
            let path = Path::new(raw.trim());
            let base = if !crate::wsl::asleep(path) && path.exists() {
                if path.is_file() {
                    path.parent().unwrap_or(path)
                } else {
                    path
                }
            } else if path.extension().is_some() {
                path.parent().unwrap_or(path)
            } else {
                path
            };
            let root = normalize_project_root(base);
            let root_str = root.to_string_lossy().replace('\\', "/");
            if root_str.is_empty()
                || root_str == "/"
                || root_str == "."
                || root_str.len() < 3
                || !looks_absolute_path(&root_str)
            {
                continue;
            }
            let entry = candidates.entry(root_str).or_insert((0, 0));
            entry.0 += 1;
            if edit_like {
                entry.1 += 1;
            }
        }
    }
    let mut best: Option<(String, usize, usize)> = None;
    for (root, (mentions, edit_mentions)) in candidates {
        if edit_mentions == 0 && mentions < 2 {
            continue;
        }
        let score = edit_mentions * 3 + mentions;
        let replace = match &best {
            None => true,
            Some((best_root, best_edit, best_mentions)) => {
                let best_score = best_edit * 3 + best_mentions;
                score > best_score || (score == best_score && root < *best_root)
            }
        };
        if replace {
            best = Some((root, edit_mentions, mentions));
        }
    }
    best.map(|(root, edit_mentions, _)| {
        let confidence = if edit_mentions >= 2 {
            0.65
        } else if edit_mentions >= 1 {
            0.5
        } else {
            0.35
        };
        (root, confidence)
    })
}

/// Re-evaluate project links for existing sessions without deleting data.
pub fn recompute_project_attributions(conn: &mut Connection) -> Result<AttributionSummary> {
    let mut summary = AttributionSummary::default();
    type SessionAttributionRow = (
        String,
        Option<String>,
        Option<i64>,
        Option<String>,
        f64,
        Option<String>,
    );
    let sessions: Vec<SessionAttributionRow> = {
        let mut stmt = conn.prepare(
            "SELECT id, cwd, project_id, project_provenance, project_confidence, file_path FROM sessions",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, f64>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows
    };

    for (id, old_cwd, old_project_id, old_provenance, old_confidence, log) in sessions {
        summary.scanned_sessions += 1;
        let had_cwd = old_cwd.is_some();
        let explicit = old_cwd
            .as_deref()
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(|c| c.to_string());
        let (new_cwd, provenance, confidence, project_id) = if let Some(cwd) = explicit {
            summary.explicit += 1;
            let pid = upsert_project_for_cwd(conn, &cwd)?;
            (Some(cwd), Some("explicit_cwd".to_string()), 1.0, pid)
        } else {
            let mut ev_stmt = conn.prepare(
                "SELECT seq, event_type, content, tool_name FROM events
                 WHERE session_id = ?1 AND event_type = 'tool_use' ORDER BY seq ASC",
            )?;
            let events = ev_stmt
                .query_map(params![id], |r| {
                    let seq: i64 = r.get(0)?;
                    let event_type: String = r.get(1)?;
                    let content: Option<String> = r.get(2)?;
                    let tool_name: Option<String> = r.get(3)?;
                    let mut ev = ParsedEvent::new(
                        seq,
                        "assistant",
                        &event_type,
                        content.unwrap_or_default(),
                    );
                    ev.tool_name = tool_name;
                    Ok(ev)
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            let log = log.unwrap_or_default();
            if let Some((inferred, confidence)) = infer_cwd_from_events(&events, &log) {
                summary.inferred += 1;
                let pid = upsert_project_for_cwd(conn, &inferred)?;
                (
                    Some(inferred),
                    Some("inferred_tool_paths".to_string()),
                    confidence,
                    pid,
                )
            } else {
                summary.unresolved += 1;
                (None, None, 0.0, None)
            }
        };

        let new_cwd = new_cwd.or(old_cwd);
        let changed = project_id != old_project_id
            || provenance != old_provenance
            || (confidence - old_confidence).abs() > 1e-9
            || new_cwd.is_some() && !had_cwd;
        if changed {
            summary.changed += 1;
            conn.execute(
                "UPDATE sessions
                 SET project_id = ?1, project_provenance = ?2, project_confidence = ?3, cwd = ?4
                 WHERE id = ?5",
                params![project_id, provenance, confidence, new_cwd, id],
            )?;
        }
    }
    Ok(summary)
}

#[cfg(test)]
pub mod test_support {
    use rusqlite::Connection;

    pub const INITIAL_MIGRATION: &str = include_str!("../../migrations/001_initial.sql");
    pub const ANALYTICS_MIGRATION: &str = include_str!("../../migrations/002_analytics.sql");
    pub const ANALYTICS_INDEX_MIGRATION: &str =
        include_str!("../../migrations/003_analytics_indexes.sql");
    pub const TELEMETRY_MIGRATION: &str =
        include_str!("../../migrations/004_telemetry_integrity.sql");
    pub const SEMANTIC_MIGRATION: &str =
        include_str!("../../migrations/005_semantic_intelligence.sql");
    pub const OPTIMIZER_MIGRATION: &str =
        include_str!("../../migrations/006_optimizer_artifacts.sql");
    pub const BENCHMARKS_MIGRATION: &str =
        include_str!("../../migrations/007_benchmarks_arena.sql");
    pub const ENVIRONMENTS_MIGRATION: &str =
        include_str!("../../migrations/008_environments_lab.sql");
    pub const CONTEXT_AB_MIGRATION: &str = include_str!("../../migrations/009_context_ab.sql");
    pub const EXECUTABLE_BENCHMARKS_MIGRATION: &str =
        include_str!("../../migrations/010_executable_benchmarks.sql");
    pub const PERF_INDEXES_MIGRATION: &str = include_str!("../../migrations/011_perf_indexes.sql");

    pub fn memory_db() -> Connection {
        let conn = Connection::open_in_memory().expect("open memory db");
        for migration in [
            INITIAL_MIGRATION,
            ANALYTICS_MIGRATION,
            ANALYTICS_INDEX_MIGRATION,
            TELEMETRY_MIGRATION,
            SEMANTIC_MIGRATION,
            OPTIMIZER_MIGRATION,
            BENCHMARKS_MIGRATION,
            ENVIRONMENTS_MIGRATION,
            CONTEXT_AB_MIGRATION,
            EXECUTABLE_BENCHMARKS_MIGRATION,
            PERF_INDEXES_MIGRATION,
            include_str!("../../migrations/015_claude_usage_owners.sql"),
            include_str!("../../migrations/017_usage_cache.sql"),
        ] {
            conn.execute_batch(migration).expect("apply schema");
        }
        conn.execute_batch(
            "ALTER TABLE sessions ADD COLUMN project_provenance TEXT;
             ALTER TABLE sessions ADD COLUMN project_confidence REAL NOT NULL DEFAULT 0.0;
             ALTER TABLE model_usage ADD COLUMN pricing_source TEXT;
             ALTER TABLE model_usage ADD COLUMN pricing_version TEXT;
             ALTER TABLE model_usage ADD COLUMN pricing_status TEXT;
             ALTER TABLE model_usage ADD COLUMN pricing_coverage REAL NOT NULL DEFAULT 1.0;
             ALTER TABLE model_usage ADD COLUMN cache_write_1h_tokens INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE events ADD COLUMN cache_write_1h_tokens INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE events ADD COLUMN rate_model TEXT;
             ALTER TABLE events ADD COLUMN speed TEXT;
             ALTER TABLE events ADD COLUMN reported_cost_usd REAL;
             ALTER TABLE events ADD COLUMN cost_usd REAL;",
        )
        .expect("apply session attribution and pricing columns");
        conn
    }

    pub fn count(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {}", table), [], |r| r.get(0))
            .expect("count")
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{count, memory_db};
    use super::*;

    #[test]
    fn truncates_multibyte_utf8_without_panicking() {
        let input = "é".repeat(MAX_EVENT_CONTENT_BYTES);
        let out = truncate_event_content(&input);
        assert!(out.ends_with("\n…[truncated]"));
        assert!(out.len() <= MAX_EVENT_CONTENT_BYTES + "\n…[truncated]".len());
        assert!(out.is_char_boundary(out.len()));

        let short = "hello";
        assert_eq!(truncate_event_content(short), "hello");
    }

    #[test]
    fn normalizes_model_names_and_excludes_synthetic() {
        assert_eq!(
            normalize_model_name(r#"{"id":"deepseek-v4-pro","providerID":"deepseek"}"#),
            Some("deepseek-v4-pro".to_string())
        );
        assert_eq!(
            normalize_model_name(r#"{"modelID":"gpt-6.3-astra"}"#),
            Some("gpt-6.3-astra".to_string())
        );
        assert_eq!(normalize_model_name("  <synthetic>  "), None);
        assert_eq!(normalize_model_name("   "), None);
        assert_eq!(
            normalize_model_name(" gemini-4-neon-medium "),
            Some("gemini-4-neon-medium".to_string())
        );
    }

    #[test]
    fn zero_token_session_with_known_model_is_recorded() {
        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        let mut session = ParsedSession::new("test:zero", "test");
        session.primary_model = Some("gemini-3-pro".to_string());
        let mut user = ParsedEvent::new(1, "user", "message", "Plan the change");
        user.timestamp = Some("2026-05-03T10:00:00Z".to_string());
        let mut assistant = ParsedEvent::new(2, "assistant", "message", "Plan complete");
        assistant.timestamp = Some("2026-05-03T10:00:01Z".to_string());
        assistant.model = Some("gemini-3-pro".to_string());
        session.events = vec![user, assistant];
        persist_parsed_session(&mut conn, session, &mut summary).unwrap();

        let (model, turns, input): (String, i64, i64) = conn
            .query_row(
                "SELECT model, turns, input_tokens FROM model_usage WHERE session_id = 'test:zero'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(model, "gemini-3-pro");
        assert!(turns >= 1);
        assert_eq!(input, 0);

        let mut synthetic = ParsedSession::new("test:synthetic", "test");
        synthetic.primary_model = Some("<synthetic>".to_string());
        let mut synthetic_ev = ParsedEvent::new(1, "assistant", "message", "hello");
        synthetic_ev.timestamp = Some("2026-05-03T10:00:00Z".to_string());
        synthetic_ev.model = Some("<synthetic>".to_string());
        synthetic.events = vec![synthetic_ev];
        persist_parsed_session(&mut conn, synthetic, &mut summary).unwrap();

        let synthetic_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM model_usage WHERE session_id = 'test:synthetic'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(synthetic_rows, 0);
        let synthetic_session_model: String = conn
            .query_row(
                "SELECT primary_model FROM sessions WHERE id = 'test:synthetic'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_ne!(synthetic_session_model, "<synthetic>".to_string());

        let overview = crate::analytics::get_overview(&conn).unwrap();
        let gemini = overview
            .top_models
            .iter()
            .find(|m| m.model == "gemini-3-pro")
            .expect("zero-token model appears in top_models");
        assert_eq!(gemini.sessions, 1);
        assert_eq!(gemini.turns, 1);
        assert_eq!(gemini.input_tokens, 0);
        assert_eq!(overview.total_models, 1);
    }

    #[test]
    fn usage_never_gets_a_1970_day() {
        assert_eq!(
            valid_usage_day(Some("2026-08-26T05:10:40Z")),
            Some("2026-08-26".to_string())
        );
        assert_eq!(valid_usage_day(Some("1970-01-01T00:00:00Z")), None);
        assert_eq!(valid_usage_day(Some("1969-12-31")), None);
        assert_eq!(valid_usage_day(Some("")), None);
        assert_eq!(valid_usage_day(None), None);

        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        let mut session = ParsedSession::new("test:no-event-ts", "deepseek_dsh");
        session.started_at = Some("2026-09-01T10:00:00Z".to_string());
        session.primary_model = Some("deepseek-v4-flash".to_string());
        let mut ev = ParsedEvent::new(1, "assistant", "message", "No event time");
        ev.model = Some("deepseek-v4-flash".to_string());
        session.events = vec![ev];
        persist_parsed_session(&mut conn, session, &mut summary).unwrap();

        let day: String = conn
            .query_row(
                "SELECT day FROM model_usage WHERE session_id = 'test:no-event-ts'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(day, "2026-09-01");

        let mut untimed = ParsedSession::new("test:untimed", "deepseek_dsh");
        untimed.primary_model = Some("deepseek-v4-flash".to_string());
        let mut untimed_ev = ParsedEvent::new(1, "assistant", "message", "No time at all");
        untimed_ev.model = Some("deepseek-v4-flash".to_string());
        untimed_ev.input_tokens = 12;
        untimed_ev.output_tokens = 3;
        untimed.events = vec![untimed_ev];
        persist_parsed_session(&mut conn, untimed, &mut summary).unwrap();
        let untimed_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM model_usage WHERE session_id = 'test:untimed'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(untimed_rows, 0);
        let pre_2020: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM model_usage WHERE day < '2020-01-01'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(pre_2020, 0);
    }

    #[test]
    fn session_spanning_multiple_days_attributes_usage_by_day() {
        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        let mut session = ParsedSession::new("test:span", "claude_code");
        session.started_at = Some("2026-06-01T23:00:00Z".to_string());
        session.primary_model = Some("gemini-2.5-pro".to_string());
        let mut u = ParsedEvent::new(1, "user", "message", "Start");
        u.timestamp = Some("2026-06-01T23:00:00Z".to_string());
        let mut a1 = ParsedEvent::new(2, "assistant", "message", "Day one work");
        a1.timestamp = Some("2026-06-01T23:30:00Z".to_string());
        a1.model = Some("gemini-2.5-pro".to_string());
        a1.input_tokens = 100;
        a1.output_tokens = 20;
        let mut a2 = ParsedEvent::new(3, "assistant", "message", "Day two work");
        a2.timestamp = Some("2026-06-02T01:00:00Z".to_string());
        a2.model = Some("gemini-2.5-pro".to_string());
        a2.input_tokens = 200;
        a2.output_tokens = 40;
        session.events = vec![u, a1, a2];
        persist_parsed_session(&mut conn, session, &mut summary).unwrap();

        let day1 =
            crate::analytics::get_overview_range(&conn, Some("2026-06-01"), Some("2026-06-01"))
                .unwrap();
        assert_eq!(day1.total_sessions, 1);
        assert_eq!(day1.total_input_tokens, 100);
        assert_eq!(day1.total_output_tokens, 20);
        let day2 =
            crate::analytics::get_overview_range(&conn, Some("2026-06-02"), Some("2026-06-02"))
                .unwrap();
        assert_eq!(day2.total_sessions, 0);
        assert_eq!(day2.total_input_tokens, 200);
        assert_eq!(day2.total_output_tokens, 40);
        let rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM model_usage WHERE session_id = 'test:span'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(rows, 2);
    }

    #[test]
    fn infers_project_from_structured_tool_paths_and_preserves_unresolved() {
        let base = std::env::temp_dir().join(format!("palinex_infer_proj_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src")).unwrap();
        let file = repo.join("src").join("main.rs");
        std::fs::write(&file, "fn main() {}").unwrap();
        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        let mut session = ParsedSession::new("test:infer", "test");
        let mut call1 = ParsedEvent::new(
            1,
            "assistant",
            "tool_use",
            serde_json::json!({"path": file.to_string_lossy()}).to_string(),
        );
        call1.tool_name = Some("Edit".to_string());
        let mut call2 = ParsedEvent::new(
            2,
            "assistant",
            "tool_use",
            serde_json::json!({"file_path": file.to_string_lossy()}).to_string(),
        );
        call2.tool_name = Some("Write".to_string());
        session.events = vec![call1, call2];
        persist_parsed_session(&mut conn, session, &mut summary).unwrap();
        let (pid, prov, conf): (Option<i64>, Option<String>, f64) = conn
            .query_row(
                "SELECT project_id, project_provenance, project_confidence FROM sessions WHERE id = 'test:infer'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert!(pid.is_some());
        assert_eq!(prov.as_deref(), Some("inferred_tool_paths"));
        assert!(conf >= 0.6);

        let mut unresolved = ParsedSession::new("test:unresolved", "test");
        let mut text_mention = ParsedEvent::new(
            1,
            "user",
            "message",
            "Please edit /tmp/not/a/structured/path",
        );
        text_mention.timestamp = Some("2026-06-01T10:00:00Z".to_string());
        unresolved.events = vec![text_mention];
        persist_parsed_session(&mut conn, unresolved, &mut summary).unwrap();
        let (pid2, prov2): (Option<i64>, Option<String>) = conn
            .query_row(
                "SELECT project_id, project_provenance FROM sessions WHERE id = 'test:unresolved'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert!(pid2.is_none());
        assert!(prov2.is_none());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn persists_multiple_models_and_repeated_scans_without_duplication() {
        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        let mut session = ParsedSession::new("test:multi", "test");
        session.primary_model = Some("model-a".to_string());

        let mut user = ParsedEvent::new(1, "user", "message", "Fix the bug");
        user.timestamp = Some("2026-05-01T10:00:00Z".to_string());
        let mut call = ParsedEvent::new(2, "assistant", "tool_use", "{\"path\":\"a\"}");
        call.timestamp = Some("2026-05-01T10:00:01Z".to_string());
        call.model = Some("model-a".to_string());
        call.tool_name = Some("Read".to_string());
        call.tool_call_id = Some("call-1".to_string());
        call.input_tokens = 100;
        call.output_tokens = 50;
        let mut failed = ParsedEvent::new(3, "user", "tool_result", "not found");
        failed.timestamp = Some("2026-05-01T10:00:02Z".to_string());
        failed.tool_result_for = Some("call-1".to_string());
        failed.is_error = true;
        let mut orphan = ParsedEvent::new(4, "user", "tool_result", "orphan failure");
        orphan.timestamp = Some("2026-05-01T10:00:03Z".to_string());
        orphan.tool_result_for = Some("missing-call".to_string());
        orphan.is_error = true;
        let mut second_model = ParsedEvent::new(5, "assistant", "message", "Switching model");
        second_model.timestamp = Some("2026-05-01T10:00:04Z".to_string());
        second_model.model = Some("model-b".to_string());
        second_model.input_tokens = 200;
        second_model.output_tokens = 100;
        let mut more_a = ParsedEvent::new(6, "assistant", "message", "More work");
        more_a.timestamp = Some("2026-05-01T10:00:05Z".to_string());
        more_a.model = Some("model-a".to_string());
        more_a.input_tokens = 50;
        more_a.output_tokens = 25;
        session.events = vec![user, call, failed, orphan, second_model, more_a];

        persist_parsed_session(&mut conn, session.clone(), &mut summary).unwrap();
        persist_parsed_session(&mut conn, session, &mut summary).unwrap();

        assert_eq!(count(&conn, "sessions"), 1);
        assert_eq!(count(&conn, "events"), 6);
        assert_eq!(count(&conn, "events_fts"), 6);
        assert_eq!(count(&conn, "tool_calls"), 1);
        assert_eq!(count(&conn, "model_usage"), 2);

        let (input, output, tool_errors): (i64, i64, i64) = conn
            .query_row(
                "SELECT input_tokens, output_tokens,
                        (SELECT is_error FROM tool_calls WHERE tool_name = 'Read')
                 FROM sessions WHERE id = 'test:multi'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(input, 350);
        assert_eq!(output, 175);
        assert_eq!(tool_errors, 1);

        let overview = crate::analytics::get_overview(&conn).unwrap();
        let model_a = overview
            .top_models
            .iter()
            .find(|m| m.model == "model-a")
            .unwrap();
        let model_b = overview
            .top_models
            .iter()
            .find(|m| m.model == "model-b")
            .unwrap();
        assert_eq!(model_a.sessions, 1);
        assert_eq!(model_a.input_tokens, 150);
        assert_eq!(model_b.sessions, 1);
        assert_eq!(model_b.input_tokens, 200);
        assert_eq!(overview.top_tools.len(), 1);
        assert_eq!(overview.top_tools[0].tool_name, "Read");
        assert_eq!(overview.top_tools[0].calls, 1);
        assert_eq!(overview.top_tools[0].errors, 1);
    }

    #[test]
    fn upgrade_from_parser_v4_reindexes_and_reconciles_claude_usage() {
        let dir = std::env::temp_dir().join(format!(
            "palinex_parser_upgrade_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sess-upgrade.jsonl");
        let lines = [
            r#"{"type":"user","sessionId":"sess-upgrade","cwd":"/tmp/synthetic-repo","timestamp":"2026-01-02T10:00:00Z","message":{"role":"user","content":"Fix the parser"}}"#,
            r#"{"type":"assistant","sessionId":"sess-upgrade","requestId":"req-upgrade","timestamp":"2026-01-02T10:00:05Z","message":{"id":"msg_upgrade","role":"assistant","model":"claude-sonnet-4","content":[{"type":"thinking","thinking":"plan"}],"usage":{"input_tokens":1000,"cache_read_input_tokens":5000,"output_tokens":10}}}"#,
            r#"{"type":"assistant","sessionId":"sess-upgrade","requestId":"req-upgrade","timestamp":"2026-01-02T10:00:06Z","message":{"id":"msg_upgrade","role":"assistant","model":"claude-sonnet-4","content":[{"type":"text","text":"Working on it"}],"usage":{"input_tokens":1000,"cache_read_input_tokens":5000,"output_tokens":50}}}"#,
            r#"{"type":"assistant","sessionId":"sess-upgrade","requestId":"req-upgrade","timestamp":"2026-01-02T10:00:07Z","message":{"id":"msg_upgrade","role":"assistant","model":"claude-sonnet-4","content":[{"type":"tool_use","id":"toolu_upgrade","name":"Read","input":{"path":"a.txt"}}],"usage":{"input_tokens":1000,"cache_read_input_tokens":5000,"output_tokens":120}}}"#,
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();

        let meta = std::fs::metadata(&path).unwrap();
        let size = meta.len() as i64;
        let mtime = meta
            .modified()
            .unwrap()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;

        let mut conn = memory_db();
        let key = path.to_string_lossy().to_string();
        // Simulated v0.2 state: same file fingerprint, parser_version 4, and
        // inflated model_usage rows from the pre-dedup parser.
        conn.execute(
            "INSERT INTO file_index (
                file_path, source_name, file_size, last_modified, last_processed_offset,
                parser_version, status, updated_at
             ) VALUES (?1, 'claude_code', ?2, ?3, ?2, 4, 'active', '2026-01-01T00:00:00Z')",
            params![key, size, mtime],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (
                id, source_name, title, started_at, ended_at,
                input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, estimated_cost_usd
             ) VALUES ('claude:sess-upgrade', 'claude_code', 'old', '2026-01-02T00:00:00Z', '2026-01-02T00:00:00Z', 10000, 1200, 50000, 0, 0.0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO model_usage (
                session_id, model, day, input_tokens, output_tokens, cache_read_tokens,
                cache_write_tokens, turns, estimated_cost_usd
             ) VALUES ('claude:sess-upgrade', 'claude-sonnet-4', '2026-01-02', 10000, 1200, 50000, 0, 1, 0.0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO benchmarks (id, name, description, version, origin, language, created_at, updated_at)
             VALUES (42, 'user-benchmark-sentinel', NULL, '1', 'user', 'Rust', '2026-01-01', '2026-01-01')",
            [],
        )
        .unwrap();

        let (needs, detected_size, detected_mtime) = file_needs_indexing(&conn, &path).unwrap();
        assert!(needs, "parser_version change must force re-indexing");
        assert_eq!(detected_size, size);
        assert_eq!(detected_mtime, mtime);

        let mut summary = ScanSummary::default();
        claude::index_claude_dir(&mut conn, &dir, &mut summary).unwrap();
        assert_eq!(summary.files_scanned, 1);
        assert_eq!(summary.files_skipped, 0);

        let indexed_version: i64 = conn
            .query_row(
                "SELECT parser_version FROM file_index WHERE file_path = ?1",
                params![key],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(indexed_version, source_parser_version("claude_code"));

        let mut fresh = memory_db();
        let mut fresh_summary = ScanSummary::default();
        claude::index_claude_dir(&mut fresh, &dir, &mut fresh_summary).unwrap();

        type UsageTotals = (i64, i64, i64, i64, i64);
        let usage_totals = |db: &Connection| -> UsageTotals {
            db.query_row(
                "SELECT COALESCE(SUM(input_tokens),0), COALESCE(SUM(output_tokens),0),
                        COALESCE(SUM(cache_read_tokens),0), COALESCE(SUM(cache_write_tokens),0),
                        COUNT(*)
                 FROM model_usage WHERE session_id = 'claude:sess-upgrade'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .unwrap()
        };
        let upgraded_totals = usage_totals(&conn);
        let fresh_totals = usage_totals(&fresh);
        assert_eq!(
            upgraded_totals, fresh_totals,
            "upgraded DB usage must exactly match a fresh index of the same file"
        );
        assert_eq!(upgraded_totals, (1000, 120, 5000, 0, 1));
        assert_eq!(count(&conn, "events"), count(&fresh, "events"));
        assert_eq!(count(&conn, "events_fts"), count(&conn, "events"));
        assert_eq!(count(&conn, "events_fts"), count(&fresh, "events_fts"));

        let sentinel: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM benchmarks WHERE id = 42 AND name = 'user-benchmark-sentinel'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(sentinel, 1, "user-generated benchmark rows must survive");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
