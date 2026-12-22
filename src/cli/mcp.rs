//! `palinex mcp`: a local stdio MCP server, so coding agents can ask for
//! recorded project knowledge themselves.
//!
//! Two tools only. Every registered tool costs context in each session, and
//! small answers are the point. Results are scoped to the project of the
//! working directory; other projects are never searched. Nothing is sent
//! anywhere: requests are answered from the local index.

use std::io::{BufRead, Write};

use anyhow::{anyhow, Result};
use rusqlite::Connection;
use serde_json::{json, Value};

use super::{prepare_project, recall};
use crate::context_retrieval::{assemble_task_handoff, ContextBudget, ContextQuery};
use crate::database::Database;
use crate::project_intel;

const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const MAX_RECALL_RESULTS: usize = 5;

fn tools() -> Value {
    json!([
        {
            "name": "palinex_context",
            "description": "Project knowledge recorded in earlier coding sessions: required build setup, verification commands that passed, files and symbols relevant to a task, and known failures. Call once at the start of a task, before searching the repository.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "task": { "type": "string", "description": "The task, with any file, symbol or error names you know" },
                    "paths": { "type": "array", "items": { "type": "string" }, "description": "Files you already expect to touch" }
                },
                "required": ["task"]
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false }
        },
        {
            "name": "palinex_recall",
            "description": "Search earlier coding sessions of this project for an error message, command or decision. Call when a command fails unexpectedly.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Error text, command or topic" }
                },
                "required": ["query"]
            },
            "annotations": { "readOnlyHint": true, "openWorldHint": false }
        }
    ])
}

fn text_argument<'a>(args: &'a Value, name: &str) -> Result<&'a str> {
    args.get(name)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow!("Missing required text argument `{name}`."))
}

fn call_tool(conn: &Connection, project_id: i64, name: &str, args: &Value) -> Result<String> {
    match name {
        "palinex_context" => {
            let task = text_argument(args, "task")?.to_string();
            let relevant_paths = args
                .get("paths")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let project_root = prepare_project(conn, project_id)?;
            let handoff = assemble_task_handoff(
                conn,
                &ContextQuery {
                    project_id,
                    task: Some(task),
                    relevant_paths,
                    budget: ContextBudget::Standard,
                    project_root,
                    ..ContextQuery::default()
                },
            )?;
            Ok(handoff.markdown)
        }
        "palinex_recall" => {
            let query = text_argument(args, "query")?;
            prepare_project(conn, project_id)?;
            let found = recall::run_recall(conn, Some(project_id), query, MAX_RECALL_RESULTS)?;
            Ok(found.format_brief())
        }
        _ => Err(anyhow!("Unknown tool `{name}`.")),
    }
}

/// Answer one JSON-RPC message. Notifications get no answer.
fn handle(conn: &Connection, project: Option<i64>, message: &Value) -> Option<Value> {
    let id = message.get("id")?.clone();
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let result = match message.get("method").and_then(Value::as_str) {
        Some("initialize") => {
            let asked = params.get("protocolVersion").and_then(Value::as_str);
            let version = asked
                .filter(|v| PROTOCOL_VERSIONS.contains(v))
                .unwrap_or(PROTOCOL_VERSIONS[0]);
            json!({
                "protocolVersion": version,
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "palinex", "version": env!("CARGO_PKG_VERSION") }
            })
        }
        Some("ping") => json!({}),
        Some("tools/list") => json!({ "tools": tools() }),
        Some("tools/call") => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            let outcome = match project {
                Some(project_id) => call_tool(conn, project_id, name, &args),
                None => Err(anyhow!(
                    "No earlier sessions are indexed for this directory. Continue without recorded context."
                )),
            };
            let (text, is_error) = match outcome {
                Ok(text) => (text, false),
                Err(err) => (err.to_string(), true),
            };
            json!({ "content": [{ "type": "text", "text": text }], "isError": is_error })
        }
        method => {
            let message = format!("Method not found: {}", method.unwrap_or("(none)"));
            return Some(json!({
                "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": message }
            }));
        }
    };
    Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
}

/// Index new sessions in a separate process, so answers never wait for it and
/// its progress lines cannot corrupt the protocol on stdout. An engine or
/// another scan that holds the lock already does this work.
fn start_background_scan(database: &std::path::Path) {
    use std::process::{Command, Stdio};
    if crate::engine::lock::holder(database).is_some() {
        return;
    }
    if let Ok(exe) = std::env::current_exe() {
        let _ = Command::new(exe)
            .args(["scan", "--background"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

pub fn run_mcp(args: &[String]) -> Result<()> {
    let db = Database::open_default()?;
    let conn = db.conn.lock().unwrap();
    crate::sources::apply_filter(&conn, true)?;
    let cwd = std::env::current_dir()?;
    let explicit = super::parse_project_id(args)?;
    if !super::has_flag(args, "--no-scan") {
        start_background_scan(&db.path);
    }
    let mut project = explicit;
    let mut stdout = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        // A first scan may index this project while the server is running.
        if project.is_none() {
            project = project_intel::resolve_project_for_cwd(&conn, &cwd)?;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(message) => handle(&conn, project, &message),
            Err(_) => Some(json!({
                "jsonrpc": "2.0", "id": null,
                "error": { "code": -32700, "message": "Parse error" }
            })),
        };
        if let Some(reply) = reply {
            writeln!(stdout, "{reply}")?;
            stdout.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(project: Option<i64>, message: Value) -> Option<Value> {
        let path = std::env::temp_dir().join(format!(
            "palinex_mcp_{}_{:?}.db",
            std::process::id(),
            std::thread::current().id()
        ));
        let db = Database::open(&path).unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute(
            "INSERT OR IGNORE INTO projects (id, name, root_path, created_at, updated_at)
             VALUES (1, 'demo', '/nowhere/demo', '2026-01-01', '2026-01-01')",
            [],
        )
        .unwrap();
        let reply = handle(&conn, project, &message);
        drop(conn);
        drop(db);
        for ext in ["db", "db-wal", "db-shm"] {
            let _ = std::fs::remove_file(path.with_extension(ext));
        }
        reply
    }

    #[test]
    fn handshake_negotiates_and_lists_two_tools() {
        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}});
        assert_eq!(
            ask(None, init).unwrap()["result"]["protocolVersion"],
            "2025-03-26"
        );
        let list = ask(None, json!({"jsonrpc":"2.0","id":2,"method":"tools/list"})).unwrap();
        assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 2);
        let note = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        assert!(ask(None, note).is_none());
        let bad = ask(None, json!({"jsonrpc":"2.0","id":3,"method":"nope"})).unwrap();
        assert_eq!(bad["error"]["code"], -32601);
    }

    #[test]
    fn calls_answer_or_explain() {
        let call = |args: Value| json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"palinex_context","arguments":args}});
        let ok = ask(Some(1), call(json!({"task":"fix login"}))).unwrap();
        assert_eq!(ok["result"]["isError"], false);
        assert!(ok["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Task handoff: demo"));
        let missing = ask(Some(1), call(json!({}))).unwrap();
        assert_eq!(missing["result"]["isError"], true);
        let unindexed = ask(None, call(json!({"task":"x"}))).unwrap();
        assert_eq!(unindexed["result"]["isError"], true);
    }
}
