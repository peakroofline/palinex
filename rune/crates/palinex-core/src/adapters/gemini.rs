use anyhow::Result;
use rusqlite::Connection;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use walkdir::WalkDir;

use super::{
    content_text, file_needs_indexing, mark_file_indexed, persist_parsed_session, ParsedEvent,
    ParsedSession, ScanSummary,
};

pub fn index_gemini_dir(
    conn: &mut Connection,
    root: &Path,
    summary: &mut ScanSummary,
) -> Result<()> {
    let mut folders: Option<HashMap<String, String>> = None;
    for entry in WalkDir::new(root)
        .max_depth(6)
        .into_iter()
        .filter_map(|e| e.ok())
    {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
        if ext != "json" && ext != "jsonl" {
            continue;
        }
        if path.file_name().and_then(|s| s.to_str()) == Some(".project_root") {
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

        let folders = match &mut folders {
            Some(folders) => folders,
            none => none.insert(folder_hashes(conn, root)?),
        };
        if let Err(e) = index_gemini_file(conn, path, folders, summary) {
            summary.errors.push(format!("{}: {}", path.display(), e));
            continue;
        }

        mark_file_indexed(conn, path, "gemini_cli", size, mtime)?;
        summary.files_scanned += 1;
    }
    Ok(())
}

/// Gemini names the folder of a project after the SHA-256 of its path. This
/// finds the path among the folders that Palinex or Gemini already know.
fn folder_hashes(conn: &Connection, root: &Path) -> Result<HashMap<String, String>> {
    let mut known: Vec<String> = conn
        .prepare(
            "SELECT root_path FROM projects WHERE root_path IS NOT NULL
             UNION SELECT cwd FROM sessions WHERE cwd IS NOT NULL",
        )?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let home = root.parent().unwrap_or(root);
    for (file, list) in [("projects.json", "/projects"), ("trustedFolders.json", "")] {
        let text = std::fs::read(home.join(file)).unwrap_or_default();
        let json: Value = serde_json::from_slice(&text).unwrap_or_default();
        if let Some(folders) = json.pointer(list).and_then(Value::as_object) {
            known.extend(folders.keys().cloned());
        }
    }
    let mut hashes = HashMap::new();
    for folder in known {
        for spelling in [folder.replace('/', "\\"), folder.replace('\\', "/")] {
            let hash = Sha256::digest(spelling.as_bytes());
            let hash = hash.iter().map(|b| format!("{b:02x}")).collect();
            hashes.insert(hash, folder.clone());
        }
    }
    Ok(hashes)
}

/// The hash in the path of a log, when its folder is named after one.
fn folder_hash(path: &Path) -> Option<&str> {
    path.ancestors()
        .filter_map(|p| p.file_name()?.to_str())
        .find(|name| name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn index_gemini_file(
    conn: &mut Connection,
    path: &Path,
    folders: &HashMap<String, String>,
    summary: &mut ScanSummary,
) -> Result<()> {
    let values = read_values(path)?;
    if values.is_empty() {
        return Ok(());
    }

    let mut session_id = path
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let mut title: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut started_at: Option<String> = None;
    let mut ended_at: Option<String> = None;
    let mut primary_model: Option<String> = None;
    let mut events: Vec<ParsedEvent> = Vec::new();
    let mut seq = 0i64;
    let mut seen_user_messages: HashSet<String> = HashSet::new();

    for val in &values {
        if let Some(sid) = val
            .get("sessionId")
            .or_else(|| val.get("session_id"))
            .and_then(|v| v.as_str())
        {
            if !sid.trim().is_empty() {
                session_id = sid.to_string();
            }
        }
        if started_at.is_none() {
            if let Some(t) = val
                .get("startTime")
                .or_else(|| val.get("start_time"))
                .and_then(|v| v.as_str())
            {
                started_at = Some(t.to_string());
            }
        }
        if let Some(t) = val
            .get("lastUpdated")
            .or_else(|| val.get("last_updated"))
            .and_then(|v| v.as_str())
        {
            ended_at = Some(t.to_string());
        }
        if let Some(m) = val.get("model").and_then(|v| v.as_str()) {
            if !m.trim().is_empty() && primary_model.is_none() {
                primary_model = Some(m.to_string());
            }
        }
        if cwd.is_none() {
            cwd = val
                .get("cwd")
                .or_else(|| val.get("project_root"))
                .or_else(|| val.get("workspace"))
                .and_then(|v| v.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
        }

        let msg_list: Vec<&Value> =
            if let Some(arr) = val.get("messages").and_then(|v| v.as_array()) {
                arr.iter().collect()
            } else if val.get("type").and_then(|v| v.as_str()).is_some()
                || val.get("role").and_then(|v| v.as_str()).is_some()
            {
                vec![val]
            } else {
                Vec::new()
            };

        for msg in msg_list {
            let raw_type = msg
                .get("type")
                .or_else(|| msg.get("role"))
                .and_then(|v| v.as_str())
                .unwrap_or("gemini");
            let role = match raw_type {
                "user" => "user",
                "gemini" | "model" | "assistant" => "assistant",
                "tool" | "tool_result" => "tool",
                "info" | "warning" | "error" => "system",
                _ => "assistant",
            };
            let text = extract_text(msg.get("content"));
            if role == "user" {
                let normalized = text.trim();
                if normalized.is_empty() {
                    continue;
                }
                if !seen_user_messages.insert(normalized.to_string()) {
                    continue;
                }
            }
            let ts = msg
                .get("timestamp")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            if let Some(ref t) = ts {
                if started_at.is_none() {
                    started_at = Some(t.clone());
                }
                ended_at = Some(t.clone());
            }
            let model = msg
                .get("model")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(|s| s.to_string())
                .or_else(|| primary_model.clone());
            if primary_model.is_none() {
                if let Some(ref m) = model {
                    if !m.trim().is_empty() {
                        primary_model = Some(m.clone());
                    }
                }
            }

            if role == "user" && title.is_none() && !text.trim().is_empty() {
                title = Some(
                    text.lines()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(120)
                        .collect(),
                );
            }

            let tokens = msg.get("tokens");
            // `input` includes the cached part. Thinking is billed as output, and
            // tool results added to the prompt as input.
            let count = |name: &str| {
                tokens
                    .and_then(|t| t.get(name))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(0)
            };
            let cached = count("cached");
            let in_tok = (count("input") - cached).max(0) + count("tool");
            let out_tok = count("output") + count("thoughts");

            let thoughts = msg["thoughts"].as_array().into_iter().flatten();
            let thinking = thoughts
                .flat_map(|t| [&t["subject"], &t["description"]])
                .filter_map(|t| t.as_str().filter(|t| !t.trim().is_empty()))
                .collect::<Vec<_>>()
                .join("\n");
            if !thinking.is_empty() {
                seq += 1;
                let mut ev = ParsedEvent::new(seq, "assistant", "thinking", thinking);
                ev.timestamp = ts.clone();
                ev.model = model.clone();
                events.push(ev);
            }

            seq += 1;
            let mut ev = ParsedEvent::new(seq, role, "message", text);
            ev.timestamp = ts.clone();
            ev.model = model.clone();
            ev.input_tokens = in_tok;
            ev.output_tokens = out_tok;
            ev.cache_read_tokens = cached;
            ev.is_error = raw_type == "error";
            events.push(ev);

            if let Some(tool_calls) = msg.get("toolCalls").and_then(|v| v.as_array()) {
                for tc in tool_calls {
                    let name = tc
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("tool")
                        .to_string();
                    let args = tc.get("args").map(value_to_text).unwrap_or_default();
                    let status = tc.get("status").and_then(|v| v.as_str()).unwrap_or("");
                    let result = result_text(&tc["result"]);
                    // The result/status lives in the same toolCalls object, so the
                    // association is structural; use a source id when available.
                    let call_id = tc
                        .get("id")
                        .or_else(|| tc.get("callId"))
                        .or_else(|| tc.get("call_id"))
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| format!("gemini:call:{}", seq + 1));

                    seq += 1;
                    let mut use_ev = ParsedEvent::new(seq, "assistant", "tool_use", args);
                    use_ev.timestamp = ts.clone();
                    use_ev.model = model.clone();
                    use_ev.tool_name = Some(name);
                    use_ev.tool_call_id = Some(call_id.clone());
                    events.push(use_ev);

                    if tc.get("result").is_some() || !status.is_empty() {
                        seq += 1;
                        let is_error = !status.is_empty() && status != "success";
                        let mut res_ev = ParsedEvent::new(seq, "tool", "tool_result", result);
                        res_ev.timestamp = ts.clone();
                        res_ev.model = model.clone();
                        res_ev.tool_result_for = Some(call_id);
                        res_ev.is_error = is_error;
                        events.push(res_ev);
                    }
                }
            }
        }
    }

    if events.is_empty() {
        return Ok(());
    }

    if cwd.is_none() {
        cwd = find_project_root(path);
    }
    let hash = folder_hash(path);
    if cwd.is_none() {
        cwd = hash.and_then(|hash| folders.get(hash).cloned());
    }

    let mut session = ParsedSession::new(format!("gemini:{session_id}"), "gemini_cli");
    session.file_path = Some(path.to_string_lossy().to_string());
    session.title = title;
    session.cwd = cwd;
    session.project_missing_reason = hash.map(|_| "unknown_folder_hash");
    session.primary_model = primary_model;
    session.started_at = started_at;
    session.ended_at = ended_at;
    session.events = events;

    persist_parsed_session(conn, session, summary)
}

fn read_values(path: &Path) -> Result<Vec<Value>> {
    let file = File::open(path)?;
    if path.extension().and_then(|s| s.to_str()) == Some("jsonl") {
        let reader = BufReader::new(file);
        let mut out = Vec::new();
        for line in reader.lines().map_while(|l| l.ok()) {
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(t) {
                out.push(v);
            }
        }
        return Ok(out);
    }
    let reader = BufReader::new(file);
    match serde_json::from_reader::<_, Value>(reader) {
        Ok(v) => Ok(vec![v]),
        Err(_) => Ok(Vec::new()),
    }
}

/// The output of a tool, without the envelope of the Gemini API.
fn result_text(result: &Value) -> String {
    let parts = match result {
        Value::Array(parts) => &parts[..],
        one => std::slice::from_ref(one),
    };
    let texts = parts.iter().map(|part| {
        let response = &part["functionResponse"]["response"];
        match (&response["output"], &response["error"]) {
            (Value::Null, Value::Null) => content_text(part),
            (Value::Null, error) => content_text(error),
            (output, _) => content_text(output),
        }
    });
    let texts: Vec<String> = texts.filter(|text| !text.is_empty()).collect();
    texts.join("\n")
}

fn extract_text(content: Option<&Value>) -> String {
    let Some(c) = content else {
        return String::new();
    };
    if let Some(s) = c.as_str() {
        return s.to_string();
    }
    if let Some(arr) = c.as_array() {
        let mut parts = Vec::new();
        for item in arr {
            if let Some(s) = item.as_str() {
                parts.push(s.to_string());
            } else if let Some(t) = item.get("text").and_then(|v| v.as_str()) {
                parts.push(t.to_string());
            } else if item["inlineData"].is_object() {
                parts.push(content_text(item));
            }
        }
        return parts.join("\n");
    }
    if let Some(t) = c.get("text").and_then(|v| v.as_str()) {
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

fn find_project_root(path: &Path) -> Option<String> {
    let mut cur = path.parent();
    for _ in 0..5 {
        let dir = cur?;
        let marker = dir.join(".project_root");
        if let Ok(text) = std::fs::read_to_string(&marker) {
            let trimmed = text.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        cur = dir.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::{count, memory_db};

    #[test]
    fn deduplicates_replayed_user_messages_and_skips_empty_ones() {
        let dir =
            std::env::temp_dir().join(format!("palinex_gemini_dedupe_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let proj = dir.join("hash");
        std::fs::create_dir_all(proj.join("chats")).unwrap();
        let content = r#"{
          "sessionId":"gem-dedupe","startTime":"2026-02-02T10:00:00Z",
          "messages":[
            {"type":"user","content":"   ","timestamp":"2026-02-02T10:00:00Z"},
            {"type":"user","content":"Fix the parser","timestamp":"2026-02-02T10:00:01Z"},
            {"type":"user","content":"Fix the parser","timestamp":"2026-02-02T10:00:02Z"},
            {"type":"gemini","model":"gemini-2.5-pro","content":[{"text":"Working on it"}],"timestamp":"2026-02-02T10:00:03Z"}
          ]
        }"#;
        std::fs::write(proj.join("chats").join("session-dedupe.json"), content).unwrap();
        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_gemini_dir(&mut conn, &dir, &mut summary).unwrap();
        assert_eq!(count(&conn, "events"), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn indexes_synthetic_gemini_json() {
        let dir = std::env::temp_dir().join(format!("palinex_gemini_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let proj = dir.join("abc123");
        std::fs::create_dir_all(proj.join("chats")).unwrap();
        std::fs::write(proj.join(".project_root"), "/tmp/synthetic-gemini").unwrap();
        let path = proj.join("chats").join("session-001.json");
        let content = r#"{
          "sessionId": "gem-001",
          "projectHash": "abc123",
          "startTime": "2026-02-01T12:00:00Z",
          "lastUpdated": "2026-02-01T12:02:00Z",
          "messages": [
            {"type":"user","content":"List files","timestamp":"2026-02-01T12:00:00Z"},
            {"type":"gemini","model":"gemini-2.5-pro","content":[{"text":"I will list them."}],"timestamp":"2026-02-01T12:00:05Z","tokens":{"input":300,"output":60,"cached":40,"thoughts":5},"toolCalls":[{"name":"run_shell_command","args":{"command":"ls"},"result":"a.txt","status":"success"}]},
            {"type":"gemini","model":"gemini-2.5-pro","content":[{"text":"No, that's wrong, try again"}],"timestamp":"2026-02-01T12:01:00Z","toolCalls":[{"name":"read_file","args":{"path":"missing"},"result":"not found","status":"error"}]}
          ]
        }"#;
        std::fs::write(&path, content).unwrap();

        let mut conn = memory_db();
        let mut summary = ScanSummary::default();
        index_gemini_dir(&mut conn, &dir, &mut summary).unwrap();

        assert_eq!(summary.sessions_indexed, 1);
        assert_eq!(count(&conn, "sessions"), 1);
        assert_eq!(count(&conn, "events"), 7);
        assert_eq!(count(&conn, "events_fts"), 7);
        assert_eq!(count(&conn, "tool_calls"), 2);
        assert_eq!(count(&conn, "model_usage"), 1);

        let (cwd, errors, tools): (String, i64, i64) = conn
            .query_row(
                "SELECT cwd, error_signals, tool_call_count FROM sessions WHERE id = 'gemini:gem-001'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(cwd, "/tmp/synthetic-gemini");
        assert_eq!(errors, 1);
        assert_eq!(tools, 2);

        let (read_err, shell_err): (i64, i64) = conn
            .query_row(
                "SELECT (SELECT is_error FROM tool_calls WHERE tool_name = 'read_file'), (SELECT is_error FROM tool_calls WHERE tool_name = 'run_shell_command')",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(read_err, 1);
        assert_eq!(shell_err, 0);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
