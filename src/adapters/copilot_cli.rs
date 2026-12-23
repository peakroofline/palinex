use anyhow::Result;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

use super::{
    content_text, file_needs_indexing, mark_file_indexed, persist_parsed_session, ParsedEvent,
    ParsedSession, ScanSummary,
};

pub fn index_copilot_dir(
    conn: &mut Connection,
    root: &Path,
    summary: &mut ScanSummary,
) -> Result<()> {
    for entry in WalkDir::new(root)
        .max_depth(4)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
            continue;
        }
        let (needs, size, mtime) = match file_needs_indexing(conn, path) {
            Ok(v) => v,
            Err(_) => continue,
        };
        if !needs {
            summary.files_skipped += 1;
            continue;
        }
        if let Err(e) = index_copilot_file(conn, path, summary) {
            summary.errors.push(format!("{}: {}", path.display(), e));
            continue;
        }
        mark_file_indexed(conn, path, "copilot_cli", size, mtime)?;
        summary.files_scanned += 1;
    }
    Ok(())
}

fn session_uuid_for(path: &Path) -> String {
    let file_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_lowercase();
    if file_name == "events.jsonl" {
        if let Some(parent) = path.parent().and_then(|p| p.file_name()) {
            return parent.to_string_lossy().to_string();
        }
    }
    path.file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn find_workspace_yaml(path: &Path) -> Option<PathBuf> {
    if let Some(parent) = path.parent() {
        let candidate = parent.join("workspace.yaml");
        if candidate.exists() {
            return Some(candidate);
        }
        let candidate_yml = parent.join("workspace.yml");
        if candidate_yml.exists() {
            return Some(candidate_yml);
        }
    }
    for ext in ["yaml", "yml"] {
        let candidate = path.with_extension(ext);
        if candidate.exists() {
            return Some(candidate);
        }
    }
    None
}

fn parse_workspace_yaml(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim();
        if ![
            "cwd",
            "git_root",
            "repository",
            "folder",
            "root",
            "workspace",
        ]
        .iter()
        .any(|k| key.eq_ignore_ascii_case(k))
        {
            continue;
        }
        let value = value.trim().trim_matches('"').trim_matches('\'');
        if !value.is_empty() && !value.starts_with('{') && !value.starts_with('[') {
            return Some(value.to_string());
        }
    }
    None
}

fn index_copilot_file(conn: &mut Connection, path: &Path, summary: &mut ScanSummary) -> Result<()> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let mut values = Vec::new();
    for line in reader.lines().map_while(|l| l.ok()) {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(t) {
            values.push(v);
        }
    }
    if values.is_empty() {
        return Ok(());
    }

    let uuid = session_uuid_for(path);
    let mut title: Option<String> = None;
    let mut started_at: Option<String> = None;
    let mut ended_at: Option<String> = None;
    let mut primary_model: Option<String> = None;
    let mut events: Vec<ParsedEvent> = Vec::new();
    let mut seq = 0i64;
    let mut context = &Value::Null;
    let mut current_model: Option<String> = None;
    // Output tokens of the replies since the last shutdown, by model.
    let mut counted: HashMap<String, i64> = HashMap::new();

    for val in &values {
        let ev_type = val
            .get("type")
            .or_else(|| val.get("event"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let data = val.get("data").unwrap_or(val);
        let ts = val
            .get("timestamp")
            .or_else(|| data.get("timestamp"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        if let Some(ref t) = ts {
            if started_at.is_none() {
                started_at = Some(t.clone());
            }
            ended_at = Some(t.clone());
        }
        let model = data
            .get("model")
            .or_else(|| val.get("model"))
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string());
        for key in ["selectedModel", "currentModel", "newModel"] {
            if let Some(name) = data[key].as_str().filter(|s| !s.trim().is_empty()) {
                current_model = Some(name.to_string());
            }
        }
        let model = model.or_else(|| current_model.clone());
        if primary_model.is_none() {
            primary_model = model.clone();
        }

        match ev_type {
            "session.start" | "session.resume" if data["context"].is_object() => {
                context = &data["context"];
            }
            "session.error" => {
                seq += 1;
                let mut ev =
                    ParsedEvent::new(seq, "system", "message", content_text(&data["message"]));
                ev.timestamp = ts;
                ev.is_error = true;
                events.push(ev);
            }
            // Replies only name their output. The rest comes at the end.
            "session.shutdown" => {
                for (model, metrics) in data["modelMetrics"].as_object().into_iter().flatten() {
                    let count = |name: &str| metrics["usage"][name].as_i64().unwrap_or(0);
                    let (read, write) = (count("cacheReadTokens"), count("cacheWriteTokens"));
                    let known = counted.remove(model).unwrap_or(0);
                    seq += 1;
                    let mut ev = ParsedEvent::new(seq, "assistant", "usage", "");
                    ev.timestamp = ts.clone();
                    ev.model = Some(model.clone());
                    // Input includes the cached part.
                    ev.input_tokens = (count("inputTokens") - read - write).max(0);
                    ev.output_tokens = (count("outputTokens") - known).max(0);
                    ev.cache_read_tokens = read;
                    ev.cache_write_tokens = write;
                    if ev.has_tokens() {
                        events.push(ev);
                    } else {
                        seq -= 1;
                    }
                }
                counted.clear();
            }
            "user.message" | "user.turn_start" => {
                let text = extract_text(
                    data.get("content")
                        .or_else(|| data.get("text"))
                        .or_else(|| data.get("message")),
                );
                if text.trim().is_empty() {
                    continue;
                }
                if title.is_none() && !text.trim().is_empty() {
                    title = Some(
                        text.lines()
                            .next()
                            .unwrap_or("")
                            .chars()
                            .take(120)
                            .collect(),
                    );
                }
                seq += 1;
                let mut ev = ParsedEvent::new(seq, "user", "message", text);
                ev.timestamp = ts;
                ev.model = model;
                events.push(ev);
            }
            "assistant.message" | "assistant.turn_end" | "assistant.turn_start" => {
                let text = extract_text(
                    data.get("content")
                        .or_else(|| data.get("text"))
                        .or_else(|| data.get("message")),
                );
                let (in_tok, mut out_tok, cache_r, cache_w) = extract_usage(data);
                if let Some(output) = data["outputTokens"].as_i64().filter(|_| out_tok == 0) {
                    out_tok = output;
                    let model = model.clone().unwrap_or_default();
                    *counted.entry(model).or_default() += output;
                }
                let thinking = data["reasoningText"].as_str().unwrap_or_default();
                if !thinking.trim().is_empty() {
                    seq += 1;
                    let mut ev = ParsedEvent::new(seq, "assistant", "thinking", thinking);
                    ev.timestamp = ts.clone();
                    ev.model = model.clone();
                    events.push(ev);
                }
                // Turns begin and end with records that have no text.
                let blank = text.trim().is_empty();
                if blank && [in_tok, out_tok, cache_r, cache_w] == [0; 4] {
                    continue;
                }
                seq += 1;
                let kind = if blank { "usage" } else { "message" };
                let mut ev = ParsedEvent::new(seq, "assistant", kind, text);
                ev.timestamp = ts;
                ev.model = model;
                ev.input_tokens = in_tok;
                ev.output_tokens = out_tok;
                ev.cache_read_tokens = cache_r;
                ev.cache_write_tokens = cache_w;
                events.push(ev);
            }
            "tool.execution_start" | "tool.call_start" => {
                let name = data
                    .get("toolName")
                    .or_else(|| data.get("tool_name"))
                    .or_else(|| data.get("name"))
                    .or_else(|| data.get("tool"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("tool")
                    .to_string();
                let args = data
                    .get("arguments")
                    .or_else(|| data.get("args"))
                    .or_else(|| data.get("input"))
                    .or_else(|| data.get("parameters"))
                    .map(value_to_text)
                    .unwrap_or_default();
                let call_id = data
                    .get("toolCallId")
                    .or_else(|| data.get("tool_call_id"))
                    .or_else(|| data.get("callId"))
                    .or_else(|| data.get("toolUseId"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                seq += 1;
                let mut ev = ParsedEvent::new(seq, "assistant", "tool_use", args);
                ev.timestamp = ts;
                ev.model = model;
                ev.tool_name = Some(name);
                ev.tool_call_id = call_id;
                events.push(ev);
            }
            "tool.execution_complete" | "tool.call_complete" | "tool.result" => {
                let out = data
                    .get("result")
                    .or_else(|| data.get("output"))
                    .or_else(|| data.get("content"))
                    .or_else(|| data.get("error").map(|e| e.get("message").unwrap_or(e)))
                    .map(content_text)
                    .unwrap_or_default();
                let is_err = data
                    .get("success")
                    .and_then(|v| v.as_bool())
                    .map(|b| !b)
                    .unwrap_or(false)
                    || data.get("error").map(|v| !v.is_null()).unwrap_or(false)
                    || data
                        .get("status")
                        .and_then(|v| v.as_str())
                        .map(|s| {
                            let l = s.to_lowercase();
                            l.contains("error") || l.contains("fail")
                        })
                        .unwrap_or(false);
                let call_id = data
                    .get("toolCallId")
                    .or_else(|| data.get("tool_call_id"))
                    .or_else(|| data.get("callId"))
                    .or_else(|| data.get("toolUseId"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_string());
                seq += 1;
                let mut ev = ParsedEvent::new(seq, "tool", "tool_result", out);
                ev.timestamp = ts;
                ev.model = model;
                ev.tool_result_for = call_id;
                ev.is_error = is_err;
                events.push(ev);
            }
            _ => {}
        }
    }

    if events.is_empty() {
        return Ok(());
    }

    let logged = |keys: [&str; 2]| {
        let mut values = keys.iter().filter_map(|key| context[*key].as_str());
        let value = values.find(|s| !s.trim().is_empty());
        value.map(str::to_string)
    };
    let cwd = logged(["cwd", "gitRoot"])
        .or_else(|| find_workspace_yaml(path).and_then(|p| parse_workspace_yaml(&p)));

    let mut session = ParsedSession::new(format!("copilot:{uuid}"), "copilot_cli");
    session.file_path = Some(path.to_string_lossy().to_string());
    session.title = title;
    session.cwd = cwd;
    session.git_branch = logged(["branch", "gitBranch"]);
    session.git_commit = logged(["headCommit", "gitCommit"]);
    session.primary_model = primary_model;
    session.started_at = started_at;
    session.ended_at = ended_at;
    session.events = events;

    persist_parsed_session(conn, session, summary)
}

fn extract_text(v: Option<&Value>) -> String {
    let Some(v) = v else {
        return String::new();
    };
    if let Some(s) = v.as_str() {
        return s.to_string();
    }
    if let Some(arr) = v.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                parts.push(s.to_string());
            } else if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                parts.push(t.to_string());
            }
        }
        return parts.join("\n");
    }
    if let Some(t) = v.get("text").and_then(|v| v.as_str()) {
        return t.to_string();
    }
    if let Some(t) = v.get("content").and_then(|v| v.as_str()) {
        return t.to_string();
    }
    String::new()
}

fn extract_usage(data: &Value) -> (i64, i64, i64, i64) {
    let usage = data
        .get("usage")
        .or_else(|| data.get("tokenUsage"))
        .or_else(|| data.get("tokens"));
    let get = |keys: &[&str]| -> i64 {
        keys.iter()
            .find_map(|k| usage.and_then(|u| u.get(*k)).and_then(|v| v.as_i64()))
            .unwrap_or(0)
    };
    (
        get(&[
            "input_tokens",
            "inputTokens",
            "prompt_tokens",
            "promptTokens",
        ]),
        get(&[
            "output_tokens",
            "outputTokens",
            "completion_tokens",
            "completionTokens",
        ]),
        get(&["cache_read_tokens", "cached_tokens", "cacheReadTokens"]),
        get(&["cache_write_tokens", "cacheWriteTokens"]),
    )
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
    fn indexes_synthetic_copilot_dir_and_workspace_yaml() {
        let dir = std::env::temp_dir().join(format!("palinex_copilot_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sess = dir.join("uuid-001");
        std::fs::create_dir_all(&sess).unwrap();
        std::fs::write(
            sess.join("workspace.yaml"),
            "cwd: /tmp/synthetic-copilot\ngit_root: /tmp/synthetic-copilot\n",
        )
        .unwrap();
        let lines = [
            r#"{"type":"user.message","timestamp":"2026-05-01T09:00:00Z","data":{"content":"Refactor parser"}}"#,
            r#"{"type":"assistant.message","timestamp":"2026-05-01T09:00:02Z","data":{"content":"Working on it","model":"gpt-4o","usage":{"inputTokens":100,"outputTokens":20}}}"#,
            r#"{"type":"tool.execution_start","timestamp":"2026-05-01T09:00:03Z","data":{"toolCallId":"tc-1","toolName":"edit","arguments":{"file":"a.rs"}}}"#,
            r#"{"type":"tool.execution_complete","timestamp":"2026-05-01T09:00:04Z","data":{"toolCallId":"tc-1","success":false,"error":"permission denied"}}"#,
            r#"{"type":"user.message","timestamp":"2026-05-01T09:00:05Z","data":{"content":"No, that's wrong, revert"}}"#,
        ];
        std::fs::write(sess.join("events.jsonl"), lines.join("\n")).unwrap();

        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_copilot_dir(&mut conn, &dir, &mut summary).unwrap();

        assert_eq!(summary.sessions_indexed, 1);
        assert_eq!(count(&conn, "sessions"), 1);
        assert_eq!(count(&conn, "events"), 5);
        assert_eq!(count(&conn, "events_fts"), 5);
        assert_eq!(count(&conn, "tool_calls"), 1);
        assert_eq!(count(&conn, "model_usage"), 1);

        let (cwd, corr, err): (String, i64, i64) = conn
            .query_row(
                "SELECT cwd, correction_signals, error_signals FROM sessions WHERE id = 'copilot:uuid-001'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(cwd, "/tmp/synthetic-copilot");
        assert_eq!(corr, 1);
        assert_eq!(err, 1);

        let tool_error: i64 = conn
            .query_row(
                "SELECT is_error FROM tool_calls WHERE tool_name = 'edit'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(tool_error, 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
