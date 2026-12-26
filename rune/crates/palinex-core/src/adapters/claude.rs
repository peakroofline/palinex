use anyhow::Result;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use walkdir::WalkDir;

use super::{
    content_text, file_needs_indexing,
    growing::{self, Checkpoint, Lines},
    mark_file_indexed, message_text, normalize_model_name, persist_session_from, ParsedEvent,
    ParsedSession, ScanSummary,
};

pub fn index_claude_dir(
    conn: &mut Connection,
    root: &Path,
    summary: &mut ScanSummary,
) -> Result<()> {
    for entry in WalkDir::new(root).into_iter().filter_map(|e| e.ok()) {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
            continue;
        }

        index_claude_log(conn, path, &mut None, summary)?;
    }
    Ok(())
}

/// Read one log, if it changed. `point` is where the last read of a large log
/// ended its earlier part, and gets the place for the next read.
pub fn index_claude_log(
    conn: &mut Connection,
    path: &Path,
    point: &mut Option<Checkpoint<LogState>>,
    summary: &mut ScanSummary,
) -> Result<()> {
    let Ok((needs, size, mtime)) = file_needs_indexing(conn, path) else {
        return Ok(());
    };
    if !needs {
        summary.files_skipped += 1;
        return Ok(());
    }

    if let Err(e) = index_claude_file(conn, path, point, summary) {
        summary.errors.push(format!("{}: {}", path.display(), e));
        return Ok(());
    }

    mark_file_indexed(conn, path, "claude_code", size, mtime)?;
    summary.files_scanned += 1;
    Ok(())
}

pub(super) fn is_claude_subagent_path(path: &Path) -> bool {
    let in_subagents_dir = path.components().any(|c| {
        c.as_os_str()
            .to_str()
            .map(|s| s.eq_ignore_ascii_case("subagents"))
            .unwrap_or(false)
    });
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    in_subagents_dir || stem.starts_with("agent-")
}

struct UsageAggregate {
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_write_tokens: i64,
    cache_write_1h_tokens: i64,
    fast: bool,
    reported_cost_usd: Option<f64>,
    model: Option<String>,
    timestamp: Option<String>,
}

/// What the reader knows at a line, except usage.
#[derive(Clone, Default)]
pub struct LogState {
    parent_session_id: Option<String>,
    title: Option<String>,
    cwd: Option<String>,
    git_branch: Option<String>,
    started_at: Option<String>,
    ended_at: Option<String>,
    primary_model: Option<String>,
    seq: i64,
}

/// A line with text from the user, and not only the result of a tool.
fn is_user_message(line: &Value) -> bool {
    line["type"] == "user"
        && match &line["message"]["content"] {
            Value::String(text) => !text.trim().is_empty(),
            Value::Array(blocks) => {
                blocks.iter().any(|b| b["type"] == "text")
                    && blocks.iter().all(|b| b["type"] != "tool_result")
            }
            _ => false,
        }
}

fn index_claude_file(
    conn: &mut Connection,
    path: &Path,
    point: &mut Option<Checkpoint<LogState>>,
    summary: &mut ScanSummary,
) -> Result<()> {
    let earlier = point.take();
    let opened = earlier.and_then(|p| p.open(conn, path).map(|file| (p, file)));
    let (earlier, file) = match opened {
        Some((point, file)) => (Some(point), file),
        None => (None, File::open(path)?),
    };
    let (offset, line) = earlier.as_ref().map_or((0, 0), |p| (p.offset(), p.lines));
    let mut lines = Lines::new(BufReader::new(file), offset, line);

    let file_stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let is_subagent = is_claude_subagent_path(path);

    let mut state = match &earlier {
        Some(point) => point.state.clone(),
        None => LogState::default(),
    };
    // The place of the last user message, with the number of events and of
    // responses before it.
    let mut last_user: Option<((u64, usize), LogState, usize, usize)> = None;
    let mut events: Vec<ParsedEvent> = Vec::new();
    let mut event_usage_slot: Vec<Option<usize>> = Vec::new();
    let mut usage_slots: HashMap<String, usize> = HashMap::new();
    let mut usage_aggregates: Vec<UsageAggregate> = Vec::new();

    while let Some((place, val)) = lines.next_json() {
        if is_user_message(&val) {
            last_user = Some((place, state.clone(), events.len(), usage_aggregates.len()));
        }
        let LogState {
            parent_session_id,
            title,
            cwd,
            git_branch,
            started_at,
            ended_at,
            primary_model,
            seq,
        } = &mut state;

        if let Some(sid) = val.get("sessionId").and_then(|v| v.as_str()) {
            if !sid.is_empty() {
                *parent_session_id = Some(sid.to_string());
            }
        }
        if title.is_none() {
            if let Some(t) = val.get("customTitle").and_then(|v| v.as_str()) {
                if !t.trim().is_empty() {
                    *title = Some(t.trim().to_string());
                }
            }
        }
        if cwd.is_none() {
            if let Some(c) = val.get("cwd").and_then(|v| v.as_str()) {
                if !c.trim().is_empty() {
                    *cwd = Some(c.trim().to_string());
                }
            }
        }

        // Every record has the branch of that moment. The last one is where
        // the work ended. `HEAD` means that no branch was checked out.
        if let Some(branch) = val["gitBranch"].as_str() {
            if !branch.is_empty() && branch != "HEAD" {
                *git_branch = Some(branch.to_string());
            }
        }

        let ts = val
            .get("timestamp")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if let Some(ref t) = ts {
            if started_at.is_none() {
                *started_at = Some(t.clone());
            }
            *ended_at = Some(t.clone());
        }

        let rec_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if rec_type != "user" && rec_type != "assistant" {
            continue;
        }

        let msg = val.get("message").unwrap_or(&val);
        let model = msg
            .get("model")
            .and_then(|v| v.as_str())
            .and_then(normalize_model_name);
        if primary_model.is_none() {
            if let Some(ref m) = model {
                *primary_model = Some(m.clone());
            }
        }

        let usage = msg.get("usage");
        let in_tok = usage
            .and_then(|u| u.get("input_tokens"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let out_tok = usage
            .and_then(|u| u.get("output_tokens"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let cache_r = usage
            .and_then(|u| u.get("cache_read_input_tokens"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let cache_w = usage
            .and_then(|u| u.get("cache_creation_input_tokens"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let cache_w_1h = usage
            .and_then(|u| u.pointer("/cache_creation/ephemeral_1h_input_tokens"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);

        // Claude Code writes one JSONL line per content block and repeats the
        // same `usage` object on every line of a response. Deduplicate usage
        // per response via (message.id, requestId), falling back to whichever
        // of the two is present, and finally to a per-line key.
        let msg_id = msg
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let request_id = val
            .get("requestId")
            .or_else(|| msg.get("requestId"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let usage_key = match (msg_id, request_id) {
            (Some(id), Some(req)) => format!("pair:{id}\u{1f}{req}"),
            (Some(id), None) => format!("id:{id}"),
            (None, Some(req)) => format!("req:{req}"),
            (None, None) => format!("line:{}", place.1),
        };
        let usage_slot = match usage_slots.get(&usage_key).copied() {
            Some(slot) => {
                // This response started before the user message, so the
                // message is no place to continue from.
                if last_user.as_ref().is_some_and(|u| slot < u.3) {
                    last_user = None;
                }
                slot
            }
            None if earlier
                .as_ref()
                .is_some_and(|p| p.seen.contains(&growing::hash(&usage_key))) =>
            {
                // Its first part was not read this time.
                return index_claude_file(conn, path, point, summary);
            }
            None => {
                let slot = usage_aggregates.len();
                usage_slots.insert(usage_key, slot);
                usage_aggregates.push(UsageAggregate {
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    cache_write_1h_tokens: 0,
                    fast: false,
                    reported_cost_usd: None,
                    model: None,
                    timestamp: None,
                });
                slot
            }
        };
        {
            // Later block lines can report a larger `output_tokens`, so keep
            // the max per unique response key (plus model & day/timestamp).
            let agg = &mut usage_aggregates[usage_slot];
            let improved = in_tok > agg.input_tokens
                || out_tok > agg.output_tokens
                || cache_r > agg.cache_read_tokens
                || cache_w > agg.cache_write_tokens;
            agg.input_tokens = agg.input_tokens.max(in_tok);
            agg.output_tokens = agg.output_tokens.max(out_tok);
            agg.cache_read_tokens = agg.cache_read_tokens.max(cache_r);
            agg.cache_write_tokens = agg.cache_write_tokens.max(cache_w);
            agg.cache_write_1h_tokens = agg.cache_write_1h_tokens.max(cache_w_1h);
            agg.fast |= usage.and_then(|u| u.get("speed")).and_then(Value::as_str) == Some("fast");
            agg.reported_cost_usd = val
                .get("costUSD")
                .and_then(Value::as_f64)
                .or(agg.reported_cost_usd);
            if improved || agg.model.is_none() {
                if model.is_some() {
                    agg.model = model.clone();
                }
                if ts.is_some() {
                    agg.timestamp = ts.clone();
                }
            }
        }

        let ClaudeContent {
            text: text_content,
            thinking,
            tools: tool_uses,
            results: tool_results,
        } = extract_claude_content(&msg["content"]);
        let has_tool_uses = !tool_uses.is_empty();
        let has_tool_results = !tool_results.is_empty();

        if rec_type == "user" && title.is_none() && !text_content.trim().is_empty() {
            let first_line = text_content.lines().next().unwrap_or("").trim();
            if !first_line.is_empty() {
                *title = Some(first_line.chars().take(120).collect());
            }
        }

        if rec_type == "assistant" {
            let has_thinking = thinking.is_some();
            if let Some(thinking) = thinking {
                *seq += 1;
                let mut ev = ParsedEvent::new(*seq, "assistant", "thinking", thinking);
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                events.push(ev);
                event_usage_slot.push(Some(usage_slot));
            }
            if !text_content.trim().is_empty()
                || (!has_tool_uses && !has_tool_results && !has_thinking)
            {
                *seq += 1;
                let mut ev = ParsedEvent::new(*seq, "assistant", "message", text_content);
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                events.push(ev);
                event_usage_slot.push(Some(usage_slot));
            }
            for tool in tool_uses {
                *seq += 1;
                let mut ev = ParsedEvent::new(*seq, "assistant", "tool_use", tool.args);
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                ev.tool_name = Some(tool.name);
                ev.tool_call_id = tool.id;
                events.push(ev);
                event_usage_slot.push(Some(usage_slot));
            }
            for result in tool_results {
                *seq += 1;
                let mut ev = ParsedEvent::new(*seq, "assistant", "tool_result", result.content);
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                ev.tool_result_for = result.tool_use_id;
                ev.is_error = result.is_error;
                events.push(ev);
                event_usage_slot.push(Some(usage_slot));
            }
        } else {
            for result in tool_results {
                *seq += 1;
                let mut ev = ParsedEvent::new(*seq, "user", "tool_result", result.content);
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                ev.tool_result_for = result.tool_use_id;
                ev.is_error = result.is_error;
                events.push(ev);
                event_usage_slot.push(Some(usage_slot));
            }
            if !text_content.trim().is_empty() || (!has_tool_results && !has_tool_uses) {
                *seq += 1;
                let mut ev = ParsedEvent::new(*seq, "user", "message", text_content);
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                events.push(ev);
                event_usage_slot.push(Some(usage_slot));
            }
            for tool in tool_uses {
                *seq += 1;
                let mut ev = ParsedEvent::new(*seq, "assistant", "tool_use", tool.args);
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                ev.tool_name = Some(tool.name);
                ev.tool_call_id = tool.id;
                events.push(ev);
                event_usage_slot.push(Some(usage_slot));
            }
        }
    }

    if events.is_empty() {
        return Ok(());
    }
    let LogState {
        parent_session_id,
        title,
        mut cwd,
        git_branch,
        started_at,
        ended_at,
        primary_model,
        ..
    } = state;

    // Subagent transcripts share their parent `sessionId`; give each one a
    // distinct id so subagent telemetry never overwrites the parent session.
    let session_id = if is_subagent {
        match parent_session_id.as_deref() {
            Some(sid) => format!("claude:{sid}:subagent:{file_stem}"),
            None => format!("claude:subagent:{file_stem}"),
        }
    } else {
        match parent_session_id.as_deref() {
            Some(sid) => format!("claude:{sid}"),
            None => format!("claude:{file_stem}"),
        }
    };

    // A response copied from another session is already counted there.
    let mut response_keys: Vec<Option<&str>> = vec![None; usage_aggregates.len()];
    for (key, slot) in &usage_slots {
        if !key.starts_with("line:") {
            response_keys[*slot] = Some(key);
        }
    }
    let claimed_elsewhere = match earlier {
        Some(_) => claim_more_responses(conn, &session_id, &response_keys)?,
        None => claim_responses(conn, &session_id, &response_keys)?,
    };

    // Emit the deduplicated max usage once per unique response key, on the
    // first event attributed to that key. All later events of the same
    // response stay at zero so tokens are never double-counted.
    let mut usage_applied = claimed_elsewhere;
    for (idx, ev) in events.iter_mut().enumerate() {
        let Some(slot) = event_usage_slot.get(idx).copied().flatten() else {
            continue;
        };
        if usage_applied[slot] {
            continue;
        }
        usage_applied[slot] = true;
        let agg = &usage_aggregates[slot];
        ev.input_tokens = agg.input_tokens;
        ev.output_tokens = agg.output_tokens;
        ev.cache_read_tokens = agg.cache_read_tokens;
        ev.cache_write_tokens = agg.cache_write_tokens;
        ev.cache_write_1h_tokens = agg.cache_write_1h_tokens;
        ev.speed = agg.fast.then(|| "fast".to_string());
        ev.reported_cost_usd = agg.reported_cost_usd;
        if agg.model.is_some() {
            ev.model = agg.model.clone();
        }
        if agg.timestamp.is_some() {
            ev.timestamp = agg.timestamp.clone();
        }
    }

    // Attribute subagent sessions to the same project root as their parent
    // session when the transcript itself carries no `cwd`.
    if cwd.is_none() && is_subagent {
        if let Some(ref sid) = parent_session_id {
            cwd = conn
                .query_row(
                    "SELECT cwd FROM sessions WHERE id = ?1 AND cwd IS NOT NULL AND cwd != ''",
                    rusqlite::params![format!("claude:{sid}")],
                    |r| r.get::<_, String>(0),
                )
                .ok();
        }
    }

    let mut session = ParsedSession::new(session_id.as_str(), "claude_code");
    session.file_path = Some(path.to_string_lossy().to_string());
    session.title = title.or_else(|| {
        Some(if is_subagent {
            format!("Subagent {file_stem}")
        } else {
            format!("Session {file_stem}")
        })
    });
    session.cwd = cwd;
    session.primary_model = primary_model;
    session.started_at = started_at;
    session.ended_at = ended_at;
    session.git_branch = git_branch;
    if is_subagent {
        session.parent = parent_session_id.map(|sid| (format!("claude:{sid}"), "subagent"));
    }
    session.events = events;

    let split = last_user.as_ref().map(|u| u.2);
    let next = persist_session_from(
        conn,
        session,
        earlier.as_ref().map(|p| &p.earlier),
        split,
        summary,
    )?;
    *point = match (last_user, next) {
        (Some((place, state, _, slots)), Some(next)) => {
            let mut seen: HashSet<u64> = earlier.map(|p| p.seen).unwrap_or_default();
            let before = usage_slots.iter().filter(|(_, slot)| **slot < slots);
            seen.extend(before.map(|(key, _)| growing::hash(key)));
            Checkpoint::new(path, &session_id, place, state, next, seen)
        }
        _ => earlier,
    };
    Ok(())
}

/// Like `claim_responses`, for responses added to a session. The ones it owns
/// already stay.
fn claim_more_responses(
    conn: &Connection,
    session_id: &str,
    response_keys: &[Option<&str>],
) -> Result<Vec<bool>> {
    let mut claim = conn.prepare_cached(
        "INSERT OR IGNORE INTO claude_usage_owners (response_key, session_id) VALUES (?1, ?2)",
    )?;
    let mut owner =
        conn.prepare_cached("SELECT session_id FROM claude_usage_owners WHERE response_key = ?1")?;
    let mut taken = vec![false; response_keys.len()];
    for (slot, key) in response_keys.iter().enumerate() {
        if let Some(key) = key {
            claim.execute([*key, session_id])?;
            taken[slot] = owner.query_row([*key], |r| r.get::<_, String>(0))? != session_id;
        }
    }
    Ok(taken)
}

/// Record this session as the owner of each response that has no owner yet.
/// Returns, per response, whether a different session already owns it.
pub(super) fn claim_responses(
    conn: &mut Connection,
    session_id: &str,
    response_keys: &[Option<&str>],
) -> Result<Vec<bool>> {
    let tx = conn.transaction()?;
    tx.execute(
        "DELETE FROM claude_usage_owners WHERE session_id = ?1",
        [session_id],
    )?;
    let mut taken = vec![false; response_keys.len()];
    {
        let mut claim = tx.prepare(
            "INSERT OR IGNORE INTO claude_usage_owners (response_key, session_id) VALUES (?1, ?2)",
        )?;
        for (slot, key) in response_keys.iter().enumerate() {
            if let Some(key) = key {
                taken[slot] = claim.execute([*key, session_id])? == 0;
            }
        }
    }
    tx.commit()?;
    Ok(taken)
}

struct ClaudeToolUse {
    id: Option<String>,
    name: String,
    args: String,
}

struct ClaudeToolResult {
    tool_use_id: Option<String>,
    is_error: bool,
    content: String,
}

#[derive(Default)]
struct ClaudeContent {
    text: String,
    /// Present, but empty, when Claude Code did not save the thinking text.
    thinking: Option<String>,
    tools: Vec<ClaudeToolUse>,
    results: Vec<ClaudeToolResult>,
}

fn extract_claude_content(content: &Value) -> ClaudeContent {
    let Value::Array(blocks) = content else {
        return ClaudeContent {
            text: content.as_str().unwrap_or_default().to_string(),
            ..Default::default()
        };
    };
    let id = |block: &Value, keys: [&str; 2]| {
        keys.iter()
            .find_map(|key| block[*key].as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let mut out = ClaudeContent::default();
    let mut text = Vec::new();
    for block in blocks {
        match block["type"].as_str().unwrap_or("") {
            "text" | "image" | "document" => text.push(block.clone()),
            "thinking" | "redacted_thinking" => {
                let part = block["thinking"].as_str().unwrap_or_default();
                let all = out.thinking.get_or_insert_default();
                if !all.is_empty() && !part.is_empty() {
                    all.push('\n');
                }
                all.push_str(part);
            }
            "tool_use" | "server_tool_use" => out.tools.push(ClaudeToolUse {
                id: id(block, ["id", "tool_use_id"]),
                name: block["name"].as_str().unwrap_or("tool").to_string(),
                args: block
                    .get("input")
                    .or_else(|| block.get("arguments"))
                    .map(value_to_text)
                    .unwrap_or_default(),
            }),
            kind if kind.ends_with("tool_result") => out.results.push(ClaudeToolResult {
                tool_use_id: id(block, ["tool_use_id", "toolUseId"]),
                is_error: block["is_error"].as_bool().unwrap_or(false),
                content: content_text(&block["content"]),
            }),
            _ => {}
        }
    }
    out.text = message_text(&Value::Array(text));
    out
}

fn value_to_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::{count, memory_db};

    #[test]
    fn indexes_synthetic_claude_jsonl() {
        let dir = std::env::temp_dir().join(format!("palinex_claude_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sess-001.jsonl");
        let lines = [
            r#"{"type":"user","sessionId":"sess-001","cwd":"/tmp/synthetic-repo","timestamp":"2026-01-02T10:00:00Z","message":{"role":"user","content":"Add a greeting function"}}"#,
            r#"{"type":"assistant","sessionId":"sess-001","timestamp":"2026-01-02T10:00:05Z","message":{"role":"assistant","model":"claude-sonnet-4","content":[{"type":"tool_use","id":"toolu_1","name":"Read","input":{"path":"a.txt"}}],"usage":{"input_tokens":100,"output_tokens":50,"cache_read_input_tokens":10,"cache_creation_input_tokens":5}}}"#,
            r#"{"type":"user","sessionId":"sess-001","timestamp":"2026-01-02T10:00:06Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_1","is_error":true,"content":"file not found"}]}}"#,
            r#"{"type":"assistant","sessionId":"sess-001","timestamp":"2026-01-02T10:00:10Z","message":{"role":"assistant","model":"claude-sonnet-4","content":[{"type":"text","text":"I read the wrong file, let me fix it."}],"usage":{"input_tokens":120,"output_tokens":80}}}"#,
            r#"{"type":"user","sessionId":"sess-001","timestamp":"2026-01-02T10:01:00Z","message":{"role":"user","content":"No, that's wrong, revert it"}}"#,
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();

        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_claude_dir(&mut conn, &dir, &mut summary).unwrap();

        assert_eq!(summary.sessions_indexed, 1);
        assert_eq!(summary.events_indexed, 5);
        assert_eq!(count(&conn, "sessions"), 1);
        assert_eq!(count(&conn, "events"), 5);
        assert_eq!(count(&conn, "events_fts"), 5);
        assert_eq!(count(&conn, "tool_calls"), 1);
        assert_eq!(count(&conn, "model_usage"), 1);

        let (corrections, errors, tools): (i64, i64, i64) = conn
            .query_row(
                "SELECT correction_signals, error_signals, tool_call_count FROM sessions WHERE id = 'claude:sess-001'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(corrections, 1);
        assert_eq!(errors, 1);
        assert_eq!(tools, 1);

        let tool_error: i64 = conn
            .query_row(
                "SELECT is_error FROM tool_calls WHERE tool_name = 'Read'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tool_error, 1);

        let hit: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM events_fts WHERE events_fts MATCH 'greeting'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hit, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn attributes_only_matching_claude_tool_result_ids() {
        let dir =
            std::env::temp_dir().join(format!("palinex_claude_attr_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sess-attr.jsonl");
        let lines = [
            r#"{"type":"assistant","sessionId":"sess-attr","timestamp":"2026-01-02T10:00:00Z","message":{"role":"assistant","model":"claude-sonnet-4","content":[{"type":"tool_use","id":"call-a","name":"Read","input":{}},{"type":"tool_use","id":"call-b","name":"Bash","input":{"command":"false"}}]}}"#,
            r#"{"type":"user","sessionId":"sess-attr","timestamp":"2026-01-02T10:00:01Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"call-b","is_error":true,"content":"failed"},{"type":"tool_result","tool_use_id":"unmatched","is_error":true,"content":"orphan"}]}}"#,
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();
        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_claude_dir(&mut conn, &dir, &mut summary).unwrap();
        let read_err: i64 = conn
            .query_row(
                "SELECT is_error FROM tool_calls WHERE tool_name = 'Read'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let bash_err: i64 = conn
            .query_row(
                "SELECT is_error FROM tool_calls WHERE tool_name = 'Bash'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(read_err, 0);
        assert_eq!(bash_err, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deduplicates_multiblock_claude_usage_by_message_and_request_id() {
        let dir =
            std::env::temp_dir().join(format!("palinex_claude_dedup_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sess-dedup.jsonl");
        let lines = [
            r#"{"type":"assistant","sessionId":"sess-dedup","requestId":"req-dedup","timestamp":"2026-01-02T10:00:00Z","message":{"id":"msg_dedup","role":"assistant","model":"claude-sonnet-4","content":[{"type":"thinking","thinking":"plan"}],"usage":{"input_tokens":1000,"cache_read_input_tokens":5000,"output_tokens":10}}}"#,
            r#"{"type":"assistant","sessionId":"sess-dedup","requestId":"req-dedup","timestamp":"2026-01-02T10:00:01Z","message":{"id":"msg_dedup","role":"assistant","model":"claude-sonnet-4","content":[{"type":"text","text":"Working on it"}],"usage":{"input_tokens":1000,"cache_read_input_tokens":5000,"output_tokens":50}}}"#,
            r#"{"type":"assistant","sessionId":"sess-dedup","requestId":"req-dedup","timestamp":"2026-01-02T10:00:02Z","message":{"id":"msg_dedup","role":"assistant","model":"claude-sonnet-4","content":[{"type":"tool_use","id":"toolu_dedup","name":"Read","input":{"path":"a.txt"}}],"usage":{"input_tokens":1000,"cache_read_input_tokens":5000,"output_tokens":120}}}"#,
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();

        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_claude_dir(&mut conn, &dir, &mut summary).unwrap();

        let (input, output, cache_read, cache_write): (i64, i64, i64, i64) = conn
            .query_row(
                "SELECT input_tokens, output_tokens, cache_read_tokens, cache_write_tokens
                 FROM sessions WHERE id = 'claude:sess-dedup'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(input, 1000);
        assert_eq!(output, 120);
        assert_eq!(cache_read, 5000);
        assert_eq!(cache_write, 0);

        let (usage_in, usage_out, usage_cache): (i64, i64, i64) = conn
            .query_row(
                "SELECT COALESCE(SUM(input_tokens),0), COALESCE(SUM(output_tokens),0),
                        COALESCE(SUM(cache_read_tokens),0)
                 FROM model_usage WHERE session_id = 'claude:sess-dedup'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(usage_in, 1000);
        assert_eq!(usage_out, 120);
        assert_eq!(usage_cache, 5000);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn counts_a_response_copied_into_a_resumed_session_once() {
        let dir =
            std::env::temp_dir().join(format!("palinex_claude_resume_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let line = |session: &str, id: &str| {
            format!(
                r#"{{"type":"assistant","sessionId":"{session}","requestId":"r-{id}","timestamp":"2026-01-02T10:00:00Z","message":{{"id":"{id}","role":"assistant","model":"claude-sonnet-4","content":[{{"type":"text","text":"hi"}}],"usage":{{"input_tokens":100,"output_tokens":10}}}}}}"#
            )
        };
        std::fs::write(dir.join("one.jsonl"), line("one", "a")).unwrap();
        std::fs::write(
            dir.join("two.jsonl"),
            [line("two", "a"), line("two", "b")].join("\n"),
        )
        .unwrap();
        let mut conn = memory_db();
        let total = |conn: &Connection| -> i64 {
            conn.query_row("SELECT SUM(input_tokens) FROM model_usage", [], |r| {
                r.get(0)
            })
            .unwrap()
        };
        index_claude_dir(&mut conn, &dir, &mut ScanSummary::default()).unwrap();
        assert_eq!(total(&conn), 200, "responses a and b, once each");
        // Indexing one file again must not move or repeat its usage.
        for name in ["one", "two"] {
            index_claude_file(
                &mut conn,
                &dir.join(format!("{name}.jsonl")),
                &mut None,
                &mut ScanSummary::default(),
            )
            .unwrap();
            assert_eq!(total(&conn), 200, "after indexing {name} again");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn indexes_claude_subagent_jsonl_files() {
        let dir = std::env::temp_dir().join(format!(
            "palinex_claude_subagent_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let project = dir.join("project-alpha");
        let subagents = project.join("sess-001").join("subagents");
        std::fs::create_dir_all(&subagents).unwrap();

        let parent_lines = [
            r#"{"type":"user","sessionId":"sess-001","cwd":"/tmp/synthetic-repo","timestamp":"2026-01-02T10:00:00Z","message":{"role":"user","content":"Refactor the parser"}}"#,
            r#"{"type":"assistant","sessionId":"sess-001","requestId":"req-parent","timestamp":"2026-01-02T10:00:05Z","message":{"id":"msg_parent","role":"assistant","model":"claude-sonnet-4","content":[{"type":"text","text":"Done"}],"usage":{"input_tokens":100,"output_tokens":20}}}"#,
        ];
        std::fs::write(project.join("sess-001.jsonl"), parent_lines.join("\n")).unwrap();

        let subagent_lines = [
            r#"{"type":"assistant","sessionId":"sess-001","isSidechain":true,"requestId":"req-agent","cwd":"/tmp/synthetic-repo","timestamp":"2026-01-02T10:00:06Z","message":{"id":"msg_agent","role":"assistant","model":"claude-sonnet-4","content":[{"type":"text","text":"Subagent result"}],"usage":{"input_tokens":200,"output_tokens":40}}}"#,
        ];
        std::fs::write(subagents.join("agent-123.jsonl"), subagent_lines.join("\n")).unwrap();

        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_claude_dir(&mut conn, &dir, &mut summary).unwrap();

        assert_eq!(summary.files_scanned, 2);
        assert_eq!(summary.sessions_indexed, 2);
        assert_eq!(count(&conn, "sessions"), 2);

        let (sub_input, sub_output, sub_cwd, sub_project): (i64, i64, Option<String>, Option<i64>) =
            conn.query_row(
                "SELECT input_tokens, output_tokens, cwd, project_id FROM sessions
                 WHERE id = 'claude:sess-001:subagent:agent-123'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(sub_input, 200);
        assert_eq!(sub_output, 40);
        assert_eq!(sub_cwd.as_deref(), Some("/tmp/synthetic-repo"));

        let (parent_input, parent_output, parent_project): (i64, i64, Option<i64>) = conn
            .query_row(
                "SELECT input_tokens, output_tokens, project_id FROM sessions
                 WHERE id = 'claude:sess-001'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(parent_input, 100);
        assert_eq!(parent_output, 20);
        assert!(sub_project.is_some());
        assert_eq!(sub_project, parent_project);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
