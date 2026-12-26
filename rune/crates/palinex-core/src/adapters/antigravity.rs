use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde_json::Value;
use std::collections::{HashMap, VecDeque};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use super::antigravity_usage::{self, Conversation, Request};
use super::{
    content_text, file_needs_indexing, fingerprint_changed, mark_file_indexed,
    mark_fingerprint_indexed, normalize_model_name, open_external_sqlite_readonly,
    persist_parsed_session, ParsedEvent, ParsedSession, ScanSummary,
};

/// The apps that keep conversations in this format, side by side in
/// `~/.gemini`.
const APPS: [&str; 4] = [
    "antigravity",
    "antigravity-cli",
    "antigravity-ide",
    "antigravity-backup",
];

/// Index every conversation of the Antigravity app and its command-line and
/// IDE versions. `root` is the `brain` folder of the app.
pub fn index_antigravity_dir(
    conn: &mut Connection,
    root: &Path,
    summary: &mut ScanSummary,
) -> Result<()> {
    if !root.exists() {
        return Ok(());
    }
    let home = root
        .parent()
        .filter(|_| root.ends_with("brain"))
        .and_then(Path::parent);
    let apps = home.map(app_folders).unwrap_or_default();
    let mut usage = antigravity_usage::read_all(conn, &apps, &mut summary.errors)?;
    let details = conversation_details(&apps);

    let brains = if apps.is_empty() {
        vec![root.to_path_buf()]
    } else {
        apps.iter().map(|app| app.join("brain")).collect()
    };
    for brain in brains {
        let Ok(folders) = std::fs::read_dir(&brain) else {
            continue;
        };
        let mut folders: Vec<PathBuf> = folders.filter_map(|e| Some(e.ok()?.path())).collect();
        folders.sort();
        for folder in folders {
            let path = &folder
                .join(".system_generated")
                .join("logs")
                .join("transcript.jsonl");
            if !path.is_file() {
                continue;
            }
            let id = folder
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let conversation = usage.remove(&id);
            let (changed, size, mtime) = match file_needs_indexing(conn, path) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if !changed && !usage_changed(conn, conversation.as_ref())? {
                summary.files_skipped += 1;
                continue;
            }
            let requests = conversation.as_ref().map(|c| &c.requests[..]);
            if let Err(e) =
                index_antigravity_file(conn, &id, path, requests, details.get(&id), summary)
            {
                summary.errors.push(format!("{}: {}", path.display(), e));
                continue;
            }
            mark_file_indexed(conn, path, "antigravity", size, mtime)?;
            mark_usage_indexed(conn, conversation.as_ref())?;
            summary.files_scanned += 1;
        }
    }

    // Conversations whose transcript was deleted, or never written.
    for (id, conversation) in usage {
        if conversation.requests.is_empty() || !usage_changed(conn, Some(&conversation))? {
            summary.files_skipped += 1;
            continue;
        }
        let session_id = format!("antigravity:{id}");
        let has_messages: bool = conn.query_row(
            "SELECT EXISTS (SELECT 1 FROM events WHERE session_id = ?1 AND event_type != 'usage')",
            [&session_id],
            |r| r.get(0),
        )?;
        if has_messages {
            // Keep the messages that were indexed while the transcript existed.
            continue;
        }
        let mut session = ParsedSession::new(session_id, "antigravity");
        session.file_path = Some(conversation.database.to_string_lossy().to_string());
        let detail = details.get(&id);
        session.title = detail
            .and_then(|d| d.title.clone())
            .or_else(|| Some(format!("Antigravity {id}")));
        session.cwd = detail.and_then(|d| d.workspace.clone());
        session.parent = detail.and_then(ConversationDetail::parent);
        session.project_missing_reason = Some("usage_only_log");
        session.events = antigravity_usage::attach(Vec::new(), &conversation.requests);
        persist_parsed_session(conn, session, summary)?;
        mark_usage_indexed(conn, Some(&conversation))?;
        summary.files_scanned += 1;
    }
    Ok(())
}

/// Data folders of all Antigravity apps, given `~/.gemini`. T3 Code runs the
/// agent with folders of its own.
fn app_folders(gemini: &Path) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = APPS.iter().map(|app| gemini.join(app)).collect();
    let managed = [".t3", "userdata", "providers", "antigravity"]
        .iter()
        .fold(gemini.with_file_name(""), |path, name| path.join(name));
    if let Ok(profiles) = std::fs::read_dir(managed) {
        folders.extend(profiles.filter_map(|p| Some(p.ok()?.path().join("antigravity-acp"))));
    }
    folders.retain(|folder| folder.is_dir());
    folders
}

fn usage_changed(conn: &Connection, conversation: Option<&Conversation>) -> Result<bool> {
    let Some(c) = conversation else {
        return Ok(false);
    };
    let count = c.requests.len() as i64;
    fingerprint_changed(conn, &c.database.to_string_lossy(), count, c.digest())
}

fn mark_usage_indexed(conn: &Connection, conversation: Option<&Conversation>) -> Result<()> {
    let Some(c) = conversation else {
        return Ok(());
    };
    let count = c.requests.len() as i64;
    let key = c.database.to_string_lossy();
    mark_fingerprint_indexed(conn, &key, "antigravity", count, c.digest())
}

struct ConversationDetail {
    title: Option<String>,
    workspace: Option<String>,
    parent: Option<String>,
}

impl ConversationDetail {
    fn parent(&self) -> Option<(String, &'static str)> {
        let id = self.parent.as_ref()?;
        Some((format!("antigravity:{id}"), "subagent"))
    }
}

/// Titles and workspaces from the apps' own conversation lists. Transcripts
/// rarely name the workspace.
fn conversation_details(apps: &[PathBuf]) -> HashMap<String, ConversationDetail> {
    let mut details = HashMap::new();
    for app in apps {
        let path = app.join("conversation_summaries.db");
        if !path.is_file() {
            continue;
        }
        let read = || -> Result<Vec<(String, String, String, String)>> {
            let db = open_external_sqlite_readonly(&path)?;
            let mut stmt = db.prepare(
                "SELECT conversation_id, title, preview, workspace_uris FROM conversation_summaries",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
        let read_parents = || -> Result<HashMap<String, String>> {
            let db = open_external_sqlite_readonly(&path)?;
            let mut stmt = db.prepare(
                "SELECT conversation_id, parent_conversation_id FROM conversation_summaries
                 WHERE parent_conversation_id != ''",
            )?;
            let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        };
        // Older versions do not have this column.
        let mut parents = read_parents().unwrap_or_default();
        // Optional information: an unknown layout only loses the titles.
        for (id, title, preview, uris) in read().unwrap_or_default() {
            let title = [title, preview]
                .into_iter()
                .find(|t| !t.trim().is_empty())
                .map(|t| t.trim().chars().take(120).collect());
            let workspace = serde_json::from_str::<Vec<String>>(&uris)
                .unwrap_or_default()
                .first()
                .and_then(|uri| path_from_uri(uri));
            let parent = parents.remove(&id);
            let detail = ConversationDetail {
                title,
                workspace,
                parent,
            };
            details.insert(id, detail);
        }
    }
    details
}

/// `file:///c%3A/work/my%20app` to `c:/work/my app`.
pub(super) fn path_from_uri(uri: &str) -> Option<String> {
    let encoded = uri.strip_prefix("file://")?.as_bytes();
    let mut bytes = Vec::with_capacity(encoded.len());
    let mut i = 0;
    while i < encoded.len() {
        let hex = encoded
            .get(i + 1..i + 3)
            .filter(|_| encoded[i] == b'%')
            .and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        bytes.push(hex.unwrap_or(encoded[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    let path = String::from_utf8(bytes).ok()?;
    let drive = path.as_bytes().get(2) == Some(&b':');
    let path = if drive { &path[1..] } else { &path };
    (path.len() > 1).then(|| path.to_string())
}

fn index_antigravity_file(
    conn: &mut Connection,
    conversation_id: &str,
    path: &Path,
    requests: Option<&[Request]>,
    detail: Option<&ConversationDetail>,
    summary: &mut ScanSummary,
) -> Result<()> {
    // `transcript.jsonl` has long texts cut. The app writes a complete copy next
    // to it.
    let full = path.with_file_name("transcript_full.jsonl");
    let size = |path: &Path| std::fs::metadata(path).map_or(0, |m| m.len());
    let complete = size(&full) >= size(path);
    let file = File::open(if complete { &full } else { path })?;
    let reader = BufReader::new(file);
    let session_id = format!("antigravity:{conversation_id}");

    let mut title: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut started_at: Option<String> = None;
    let mut ended_at: Option<String> = None;
    let mut primary_model: Option<String> = None;
    let mut events: Vec<ParsedEvent> = Vec::new();
    let mut seq = 0i64;
    let mut pending_tool_calls: VecDeque<String> = VecDeque::new();

    for line_res in reader.lines() {
        let Ok(line) = line_res else { continue };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        let rec_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
        // What the app tells the model by itself.
        const APP_NOTES: [&str; 6] = [
            "SYSTEM_MESSAGE",
            "CHECKPOINT",
            "CONVERSATION_HISTORY",
            "EPHEMERAL_MESSAGE",
            "DIRECTORY_RULES",
            "KNOWLEDGE_ARTIFACTS",
        ];
        if rec_type.is_empty() || APP_NOTES.contains(&rec_type) {
            continue;
        }
        if cwd.is_none() {
            cwd = find_nested_workspace_path(&val);
        }
        let ts = extract_timestamp(
            val.get("created_at")
                .or_else(|| val.get("createdAt"))
                .or_else(|| val.get("timestamp")),
        );
        if let Some(ref t) = ts {
            if started_at.is_none() {
                started_at = Some(t.clone());
            }
            ended_at = Some(t.clone());
        }

        match rec_type {
            "USER_INPUT" => {
                let source = val.get("source").and_then(|v| v.as_str()).unwrap_or("");
                if source != "USER_EXPLICIT" {
                    continue;
                }
                let raw = extract_content(
                    val.get("content")
                        .or_else(|| val.get("text"))
                        .or_else(|| val.get("message")),
                );
                let text = clean_user_request(&raw);
                if text.is_empty() {
                    continue;
                }
                if title.is_none() {
                    if let Some(first_line) = text.lines().map(|l| l.trim()).find(|l| !l.is_empty())
                    {
                        title = Some(first_line.chars().take(120).collect());
                    }
                }
                pending_tool_calls.clear();
                seq += 1;
                let mut ev = ParsedEvent::new(seq, "user", "message", text);
                ev.timestamp = ts;
                events.push(ev);
            }
            "PLANNER_RESPONSE" => {
                let model = val
                    .get("model")
                    .and_then(|v| v.as_str())
                    .and_then(normalize_model_name);
                if primary_model.is_none() {
                    primary_model = model.clone();
                }
                let input_tokens = token_value(
                    &val,
                    &[
                        "input_tokens",
                        "inputTokens",
                        "input",
                        "prompt_tokens",
                        "promptTokens",
                    ],
                );
                let output_tokens = token_value(
                    &val,
                    &[
                        "output_tokens",
                        "outputTokens",
                        "output",
                        "completion_tokens",
                        "completionTokens",
                    ],
                );
                let cache_read_tokens = token_value(
                    &val,
                    &[
                        "cache_read_tokens",
                        "cached_tokens",
                        "cacheRead",
                        "cache_read_input_tokens",
                        "cached_input_tokens",
                    ],
                );
                let cache_write_tokens = token_value(
                    &val,
                    &[
                        "cache_write_tokens",
                        "cacheWrite",
                        "cache_creation_input_tokens",
                    ],
                );
                let content = extract_content(
                    val.get("content")
                        .or_else(|| val.get("text"))
                        .or_else(|| val.get("response")),
                );
                let tool_calls = val
                    .get("tool_calls")
                    .or_else(|| val.get("toolCalls"))
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();

                let thinking = val["thinking"].as_str().unwrap_or_default();
                if !thinking.trim().is_empty() {
                    seq += 1;
                    let mut ev = ParsedEvent::new(seq, "assistant", "thinking", thinking);
                    ev.timestamp = ts.clone();
                    ev.model = model.clone();
                    events.push(ev);
                }

                seq += 1;
                let mut ev = ParsedEvent::new(seq, "assistant", "message", content);
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                ev.input_tokens = input_tokens;
                ev.output_tokens = output_tokens;
                ev.cache_read_tokens = cache_read_tokens;
                ev.cache_write_tokens = cache_write_tokens;
                events.push(ev);

                pending_tool_calls.clear();
                for tc in tool_calls {
                    let name = tc
                        .get("name")
                        .or_else(|| tc.get("tool_name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let args = tc
                        .get("args")
                        .or_else(|| tc.get("arguments"))
                        .or_else(|| tc.get("input"))
                        .map(value_to_text)
                        .unwrap_or_default();
                    let call_id = tc
                        .get("id")
                        .or_else(|| tc.get("call_id"))
                        .or_else(|| tc.get("callId"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| format!("antigravity:call:{}", seq + 1));
                    seq += 1;
                    let mut use_ev = ParsedEvent::new(seq, "assistant", "tool_use", args);
                    use_ev.timestamp = ts.clone();
                    use_ev.model = model.clone();
                    use_ev.tool_name = Some(name);
                    use_ev.tool_call_id = Some(call_id.clone());
                    events.push(use_ev);
                    pending_tool_calls.push_back(call_id);
                }
            }
            // Each tool has its own type. Tools without one use GENERIC.
            _ => {
                let exit_code = val.get("exit_code").or_else(|| val.get("exitCode"));
                let failed = !val["error"].is_null()
                    || rec_type == "ERROR_MESSAGE"
                    || matches!(val["status"].as_str(), Some("ERROR" | "INVALID"));
                let is_error = failed
                    || match exit_code {
                        Some(Value::Number(n)) => n.as_i64().unwrap_or(0) != 0,
                        Some(Value::String(s)) => {
                            s.trim().parse::<i64>().map(|n| n != 0).unwrap_or(false)
                        }
                        _ => false,
                    };
                let mut content = extract_content(
                    val.get("content")
                        .or_else(|| val.get("output"))
                        .or_else(|| val.get("result"))
                        .or_else(|| val.get("text")),
                );
                if content.trim().is_empty() {
                    content = content_text(&val["error"]);
                }
                // Pair results in FIFO order with pending calls from the preceding planner response.
                let result_for = pending_tool_calls.pop_front();
                seq += 1;
                let (role, kind) = if rec_type == "ERROR_MESSAGE" && result_for.is_none() {
                    ("system", "message")
                } else {
                    ("tool", "tool_result")
                };
                let mut ev = ParsedEvent::new(seq, role, kind, content);
                ev.timestamp = ts;
                ev.is_error = is_error;
                ev.tool_result_for = result_for;
                events.push(ev);
            }
        }
    }

    // The conversation's database has the exact counts.
    if let Some(requests) = requests {
        events = antigravity_usage::attach(events, requests);
        primary_model = requests.last().map(|r| r.model.clone()).or(primary_model);
    } else {
        for event in &mut events {
            if let Some(model) = event.model.clone() {
                antigravity_usage::set_model(event, &model);
            }
        }
    }
    if events.is_empty() {
        return Ok(());
    }

    let mut session = ParsedSession::new(session_id, "antigravity");
    session.file_path = Some(path.to_string_lossy().to_string());
    session.title = title
        .or_else(|| detail.and_then(|d| d.title.clone()))
        .or_else(|| Some(format!("Antigravity {conversation_id}")));
    session.cwd = cwd.or_else(|| detail.and_then(|d| d.workspace.clone()));
    session.parent = detail.and_then(ConversationDetail::parent);
    session.primary_model = primary_model;
    session.started_at = started_at;
    session.ended_at = ended_at;
    session.events = events;

    persist_parsed_session(conn, session, summary)
}

fn extract_timestamp(value: Option<&Value>) -> Option<String> {
    let value = value?;
    if let Some(s) = value.as_str() {
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
        return None;
    }
    if let Some(ms) = value.as_i64() {
        let ms = if ms < 10_000_000_000 { ms * 1000 } else { ms };
        return DateTime::<Utc>::from_timestamp_millis(ms).map(|dt| dt.to_rfc3339());
    }
    None
}

fn find_nested_workspace_path(value: &Value) -> Option<String> {
    match value {
        Value::Object(map) => {
            for (key, val) in map {
                let lower = key.to_lowercase();
                if [
                    "cwd",
                    "workspace",
                    "workspace_path",
                    "workspacepath",
                    "workspace_folder",
                    "workspacefolder",
                    "project_root",
                    "projectroot",
                    "project_path",
                ]
                .contains(&lower.as_str())
                {
                    if let Some(s) = val.as_str() {
                        let trimmed = s.trim();
                        if !trimmed.is_empty()
                            && (trimmed.starts_with('/')
                                || trimmed.starts_with('\\')
                                || trimmed.as_bytes().get(1) == Some(&b':'))
                        {
                            return Some(trimmed.to_string());
                        }
                    }
                }
                if lower == "workspace" {
                    if let Some(obj) = val.as_object() {
                        for nested_key in ["path", "cwd", "root", "directory", "folder"] {
                            if let Some(s) = obj.get(nested_key).and_then(|v| v.as_str()) {
                                let trimmed = s.trim();
                                if !trimmed.is_empty()
                                    && (trimmed.starts_with('/')
                                        || trimmed.starts_with('\\')
                                        || trimmed.as_bytes().get(1) == Some(&b':'))
                                {
                                    return Some(trimmed.to_string());
                                }
                            }
                        }
                    }
                }
                if let Some(found) = find_nested_workspace_path(val) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => items.iter().find_map(find_nested_workspace_path),
        _ => None,
    }
}

fn token_value(val: &Value, keys: &[&str]) -> i64 {
    for container in [
        Some(val),
        val.get("usage"),
        val.get("tokens"),
        val.get("token_usage"),
        val.get("tokenUsage"),
        val.get("metrics"),
        val.get("stats"),
    ]
    .into_iter()
    .flatten()
    {
        for key in keys {
            if let Some(v) = container.get(*key) {
                if let Some(n) = v.as_i64() {
                    return n;
                }
                if let Some(s) = v.as_str() {
                    if let Ok(n) = s.parse::<i64>() {
                        return n;
                    }
                }
            }
        }
    }
    0
}

fn extract_content(value: Option<&Value>) -> String {
    let Some(value) = value else {
        return String::new();
    };
    if let Some(s) = value.as_str() {
        return s.to_string();
    }
    if let Some(arr) = value.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                parts.push(s.to_string());
            } else if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                parts.push(t.to_string());
            } else if let Some(t) = item.get("content").and_then(|v| v.as_str()) {
                parts.push(t.to_string());
            }
        }
        return parts.join("\n");
    }
    if let Some(t) = value.get("text").and_then(|v| v.as_str()) {
        return t.to_string();
    }
    if let Some(t) = value.get("content").and_then(|v| v.as_str()) {
        return t.to_string();
    }
    String::new()
}

fn value_to_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => serde_json::to_string(other).unwrap_or_default(),
    }
}

fn clean_user_request(raw: &str) -> String {
    let mut text = raw.to_string();
    if let (Some(start), Some(end)) = (text.find("<USER_REQUEST>"), text.rfind("</USER_REQUEST>")) {
        if end > start + "<USER_REQUEST>".len() {
            text = text[start + "<USER_REQUEST>".len()..end].to_string();
        }
    }
    for tag in ["ADDITIONAL_METADATA", "USER_SETTINGS_CHANGE"] {
        let open = format!("<{}>", tag);
        let close = format!("</{}>", tag);
        while let Some(start) = text.find(&open) {
            let Some(rel_end) = text[start..].find(&close) else {
                break;
            };
            let end = start + rel_end + close.len();
            text.replace_range(start..end, "");
        }
    }
    text.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::{count, memory_db};

    #[test]
    fn reads_workspace_addresses() {
        let path = |uri| path_from_uri(uri);
        assert_eq!(
            path("file:///c%3A/work/my%20app").as_deref(),
            Some("c:/work/my app")
        );
        assert_eq!(path("file:///home/me/app").as_deref(), Some("/home/me/app"));
        assert_eq!(path("vscode-remote://x"), None);
    }

    #[test]
    fn parses_nested_workspace_and_pairs_multiple_pending_tool_results_fifo() {
        let dir = std::env::temp_dir().join(format!(
            "palinex_antigravity_fifo_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = dir.join("conv-fifo").join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let lines = [
            r#"{"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-07-02T10:00:00Z","content":"<USER_REQUEST>Run two tools</USER_REQUEST>","metadata":{"workspace":{"path":"/tmp/synthetic/antigravity"}}}"#,
            r#"{"type":"PLANNER_RESPONSE","created_at":"2026-07-02T10:00:01Z","model":"gemini-4-neon-medium","usage":{"inputTokens":100,"outputTokens":20,"cache_read_input_tokens":5,"cache_creation_input_tokens":3},"content":"Running","tool_calls":[{"id":"call-a","name":"first_tool","args":{}},{"id":"call-b","name":"second_tool","args":{}}]}"#,
            r#"{"type":"GENERIC","created_at":"2026-07-02T10:00:02Z","exit_code":0,"content":"ok"}"#,
            r#"{"type":"GENERIC","created_at":"2026-07-02T10:00:03Z","exit_code":1,"content":"failed"}"#,
        ];
        std::fs::write(logs.join("transcript.jsonl"), lines.join("\n")).unwrap();
        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_antigravity_dir(&mut conn, &dir, &mut summary).unwrap();
        let (cwd, input, output, cache_r): (String, i64, i64, i64) = conn
            .query_row(
                "SELECT cwd, input_tokens, output_tokens, cache_read_tokens FROM sessions WHERE id = 'antigravity:conv-fifo'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(cwd, "/tmp/synthetic/antigravity");
        assert_eq!(input, 100);
        assert_eq!(output, 20);
        assert_eq!(cache_r, 5);
        let (first_err, second_err): (i64, i64) = conn
            .query_row(
                "SELECT (SELECT is_error FROM tool_calls WHERE tool_name='first_tool'), (SELECT is_error FROM tool_calls WHERE tool_name='second_tool')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(first_err, 0);
        assert_eq!(second_err, 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn indexes_the_longer_of_two_antigravity_transcripts() {
        let dir =
            std::env::temp_dir().join(format!("palinex_antigravity_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let logs = dir.join("conv-001").join(".system_generated").join("logs");
        std::fs::create_dir_all(&logs).unwrap();
        let lines = [
            r#"{"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-07-01T10:00:00Z","content":"<USER_REQUEST>Fix the build pipeline\nsecond line</USER_REQUEST><ADDITIONAL_METADATA>ignore me</ADDITIONAL_METADATA><USER_SETTINGS_CHANGE>ignore settings</USER_SETTINGS_CHANGE>"}"#,
            r#"{"type":"SYSTEM_MESSAGE","created_at":"2026-07-01T10:00:01Z","content":"system noise"}"#,
            r#"{"type":"PLANNER_RESPONSE","created_at":"2026-07-01T10:00:05Z","model":"gemini-4-neon-medium","input_tokens":1000,"cache_read_tokens":200,"output_tokens":150,"content":"Running tests","tool_calls":[{"name":"run_command","args":{"cmd":"cargo test"}}]}"#,
            r#"{"type":"GENERIC","created_at":"2026-07-01T10:00:06Z","exit_code":1,"content":"error: build failed"}"#,
        ];
        std::fs::write(logs.join("transcript.jsonl"), lines.join("\n")).unwrap();
        std::fs::write(
            logs.join("transcript_full.jsonl"),
            r#"{"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":"2026-07-01T11:00:00Z","content":"<USER_REQUEST>Should not be indexed</USER_REQUEST>"}"#,
        )
        .unwrap();

        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_antigravity_dir(&mut conn, &dir, &mut summary).unwrap();

        assert!(summary.errors.is_empty(), "errors: {:?}", summary.errors);
        assert_eq!(summary.sessions_indexed, 1);
        assert_eq!(count(&conn, "sessions"), 1);
        assert_eq!(count(&conn, "events"), 4);
        assert_eq!(count(&conn, "events_fts"), 4);
        assert_eq!(count(&conn, "tool_calls"), 1);
        assert_eq!(count(&conn, "model_usage"), 1);

        let (title, model, input, output, cache_r, errors): (
            String,
            String,
            i64,
            i64,
            i64,
            i64,
        ) = conn
            .query_row(
                "SELECT title, primary_model, input_tokens, output_tokens, cache_read_tokens, error_signals
                 FROM sessions WHERE id = 'antigravity:conv-001'",
                [],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(title, "Fix the build pipeline");
        assert_eq!(model, "gemini-4-neon-medium");
        assert_eq!(input, 1000);
        assert_eq!(output, 150);
        assert_eq!(cache_r, 200);
        assert_eq!(errors, 1);

        let tool_error: i64 = conn
            .query_row(
                "SELECT is_error FROM tool_calls WHERE tool_name = 'run_command'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tool_error, 1);

        let skipped_full: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM events WHERE content LIKE '%Should not be indexed%'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(skipped_full, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
