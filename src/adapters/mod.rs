pub mod antigravity;
pub mod claude;
pub mod codex;
pub mod copilot_cli;
pub mod cursor;
pub mod deepseek_dsh;
pub mod gemini;
pub mod hermes;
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
use crate::discovery::{discover_sources, upsert_project_for_cwd, upsert_sources};

pub const PARSER_VERSION: i64 = 4;
pub const MAX_EVENT_CONTENT_BYTES: usize = 32 * 1024;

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
        }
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
    let sources = discover_sources(cfg);
    upsert_sources(conn, &sources)?;

    let mut summary = ScanSummary {
        sources_detected: sources.iter().filter(|s| s.detected).count(),
        ..Default::default()
    };

    for src in &sources {
        if !src.detected {
            continue;
        }
        let sessions_before = summary.sessions_indexed;
        let events_before = summary.events_indexed;
        let files_before = summary.files_scanned;
        let skipped_before = summary.files_skipped;
        let started = std::time::Instant::now();

        let result = match src.name.as_str() {
            "claude_code" => claude::index_claude_dir(conn, &src.root_path, &mut summary),
            "codex_cli" => codex::index_codex_dir(conn, &src.root_path, &mut summary),
            "opencode" => opencode::index_opencode_dir(conn, &src.root_path, &mut summary),
            "gemini_cli" => gemini::index_gemini_dir(conn, &src.root_path, &mut summary),
            "antigravity" => antigravity::index_antigravity_dir(conn, &src.root_path, &mut summary),
            "pi" => pi::index_pi_dir(conn, &src.root_path, &mut summary),
            "deepseek_dsh" => deepseek_dsh::index_dsh_dir(conn, &src.root_path, &mut summary),
            "copilot_cli" => copilot_cli::index_copilot_dir(conn, &src.root_path, &mut summary),
            "hermes" => hermes::index_hermes_dir(conn, &src.root_path, &mut summary),
            "cursor" => cursor::index_cursor_dir(conn, &src.root_path, &mut summary),
            _ => Ok(()),
        };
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

        if let Err(e) = result {
            summary.errors.push(format!("{}: {e}", src.name));
        }
    }

    Ok(summary)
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
    type UsageRollup = (i64, i64, i64, i64, i64, f64);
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

        let has_tokens = ev.input_tokens > 0
            || ev.output_tokens > 0
            || ev.cache_read_tokens > 0
            || ev.cache_write_tokens > 0;
        let model_for_usage = ev_model.clone().or_else(|| primary_model.clone());
        if has_tokens || (is_assistant_turn && model_for_usage.is_some()) {
            let model_name = model_for_usage.unwrap_or_else(|| "unknown".to_string());
            let day = ev
                .timestamp
                .as_deref()
                .and_then(|s| s.get(0..10))
                .unwrap_or("1970-01-01")
                .to_string();
            let cost = estimate_cost_usd(
                &model_name,
                ev.input_tokens,
                ev.output_tokens,
                ev.cache_read_tokens,
            );
            total_cost += cost;
            let entry = usage_by_model_day
                .entry((model_name, day))
                .or_insert((0, 0, 0, 0, 0, 0.0));
            entry.0 += ev.input_tokens;
            entry.1 += ev.output_tokens;
            entry.2 += ev.cache_read_tokens;
            entry.3 += ev.cache_write_tokens;
            entry.4 += 1;
            entry.5 += cost;
        }
    }

    // Zero-token sessions still contribute a model row when a real model name is known.
    if total_in + total_out + total_cache_r + total_cache_w == 0 {
        if let Some(ref model) = primary_model {
            let session_day = started_at
                .as_deref()
                .or(ended_at.as_deref())
                .and_then(|s| s.get(0..10))
                .unwrap_or("1970-01-01")
                .to_string();
            let entry = usage_by_model_day
                .entry((model.clone(), session_day))
                .or_insert((0, 0, 0, 0, 0, 0.0));
            entry.4 = entry.4.max(assistant_turns.max(1));
        }
    }

    let project_id = match session.cwd.as_deref() {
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
            cache_write_tokens, estimated_cost_usd, correction_signals, error_signals
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7,
            ?8, ?9, ?10, ?11, ?12,
            ?13, ?14, ?15, ?16,
            ?17, ?18, ?19, ?20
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
            error_signals = excluded.error_signals",
        params![
            session.id,
            session.source_name,
            project_id,
            session.file_path,
            title,
            session.cwd,
            model_value,
            started_at,
            ended_at,
            session.events.len() as i64,
            user_turns,
            assistant_turns,
            tool_call_count,
            total_in,
            total_out,
            total_cache_r,
            total_cache_w,
            total_cost,
            correction_signals,
            error_signals
        ],
    )?;

    for (idx, ev) in session.events.iter().enumerate() {
        let bounded_content = truncate_event_content(&ev.content);
        let event_model = normalized_event_models.get(idx).and_then(|m| m.clone());
        tx.execute(
            "INSERT INTO events (
                session_id, seq, timestamp, role, event_type, model, content,
                tool_name, is_error, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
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
                ev.cache_write_tokens
            ],
        )?;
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

    for ((model, day), (in_t, out_t, cr, cw, turns, cost)) in usage_by_model_day {
        tx.execute(
            "INSERT INTO model_usage (session_id, model, day, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, turns, estimated_cost_usd)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![session.id, model, day, in_t, out_t, cr, cw, turns, cost],
        )?;
    }

    tx.commit()?;
    summary.sessions_indexed += 1;
    summary.events_indexed += session.events.len();
    Ok(())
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
    let existing: Option<(i64, i64, i64)> = conn
        .query_row(
            "SELECT file_size, last_modified, parser_version FROM file_index WHERE file_path = ?1",
            params![key],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;

    if let Some((old_size, old_mtime, old_ver)) = existing {
        if old_size == size && old_mtime == mtime && old_ver == PARSER_VERSION {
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
    let now = Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO file_index (file_path, source_name, file_size, last_modified, last_processed_offset, parser_version, status, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'active', ?7)
         ON CONFLICT(file_path) DO UPDATE SET
           source_name = excluded.source_name,
           file_size = excluded.file_size,
           last_modified = excluded.last_modified,
           last_processed_offset = excluded.last_processed_offset,
           parser_version = excluded.parser_version,
           status = 'active',
           updated_at = excluded.updated_at",
        params![key, source_name, size, mtime, size, PARSER_VERSION, now],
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

/// Rough per-million-token pricing table for deterministic cost estimation when billing metadata is absent.
pub fn estimate_cost_usd(
    model: &str,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
) -> f64 {
    let m = model.to_lowercase();
    let (in_rate, out_rate, cache_rate) = if m.contains("gemini") {
        if m.contains("gemini-4") || m.contains("gemini 4") {
            if m.contains("flash") {
                (0.25, 1.0, 0.06)
            } else if m.contains("pro") || m.contains("neon") || m.contains("hydrogen") {
                (2.5, 12.0, 0.6)
            } else {
                (1.25, 6.0, 0.3)
            }
        } else if m.contains("gemini-3") || m.contains("gemini 3") {
            if m.contains("flash") {
                (0.15, 0.6, 0.04)
            } else if m.contains("pro") || m.contains("neon") || m.contains("hydrogen") {
                (1.25, 10.0, 0.3125)
            } else {
                (0.75, 3.0, 0.18)
            }
        } else if m.contains("gemini-2.5") || m.contains("gemini 2.5") {
            if m.contains("flash") {
                (0.15, 0.6, 0.0375)
            } else if m.contains("pro") {
                (1.25, 10.0, 0.3125)
            } else {
                (0.5, 2.0, 0.1)
            }
        } else if m.contains("pro") || m.contains("neon") || m.contains("hydrogen") {
            (1.25, 10.0, 0.3125)
        } else if m.contains("flash") {
            (0.15, 0.6, 0.0375)
        } else {
            (0.5, 2.0, 0.1)
        }
    } else if m.contains("fable") {
        (10.0, 50.0, 1.0)
    } else if m.contains("opus") {
        (15.0, 75.0, 1.5)
    } else if m.contains("sonnet") {
        (3.0, 15.0, 0.3)
    } else if m.contains("haiku") {
        (0.8, 4.0, 0.08)
    } else if m.contains("gpt-6") {
        (3.0, 12.0, 0.3)
    } else if m.contains("gpt-5")
        || m.contains("o3")
        || m.contains("codex")
        || m.contains("gpt-4")
        || m.contains("o4")
    {
        (2.5, 10.0, 0.25)
    } else if m.contains("mistral") {
        (0.5, 1.5, 0.05)
    } else if m.contains("kimi")
        || m.contains("minimax")
        || m.contains("openrouter")
        || m.contains("space-bunny")
        || m.contains("muse")
        || m.contains("beam")
        || m.contains("auto")
    {
        (0.6, 2.4, 0.06)
    } else if m.contains("deepseek")
        || m.contains("qwen")
        || m.contains("llama")
        || m.contains("glm")
    {
        (0.4, 1.2, 0.05)
    } else {
        (1.5, 6.0, 0.15)
    };

    ((input_tokens as f64) * in_rate
        + (output_tokens as f64) * out_rate
        + (cache_read_tokens as f64) * cache_rate)
        / 1_000_000.0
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

#[cfg(test)]
pub mod test_support {
    use rusqlite::Connection;

    pub const INITIAL_MIGRATION: &str = include_str!("../../migrations/001_initial.sql");

    pub fn memory_db() -> Connection {
        let conn = Connection::open_in_memory().expect("open memory db");
        conn.execute_batch(INITIAL_MIGRATION).expect("apply schema");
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
}
