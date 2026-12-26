//! One synthetic log for each agent, with texts longer than a preview. Every
//! reader must keep the complete text, and must leave the stored rows of a log
//! alone when it did not change.

use std::path::{Path, PathBuf};

use anyhow::Result;
use rusqlite::{params, Connection};
use serde_json::{json, Value};

use super::test_support::memory_db;
use super::*;

const FAILURE: &str = "no such file";
const TIMES: [&str; 6] = [
    "2026-07-01T10:00:00Z",
    "2026-07-01T10:00:01Z",
    "2026-07-01T10:00:02Z",
    "2026-07-01T10:00:03Z",
    "2026-07-01T10:00:04Z",
    "2026-07-01T10:00:05Z",
];
const START: i64 = 1_782_900_000_000;

/// 20,000 characters or more, not all of them ASCII, with a marked end.
fn long(name: &str) -> String {
    let line = "0123456789 abcdefghij äöü 🙂 \"quoted\" \\ end of line\n";
    format!("{name} starts\n{}{name} ends", line.repeat(400))
}

fn args() -> Value {
    json!({"path": "/work/demo/a.rs", "text": long("edit")})
}

struct Case {
    session: &'static str,
    parent: Option<(&'static str, &'static str)>,
    index: fn(&mut Connection, &Path, &mut ScanSummary) -> Result<()>,
    /// Writes the log. The second time, the log has one more reply.
    write: fn(&Path, bool),
}

#[derive(Debug, Clone, PartialEq)]
struct Row {
    id: i64,
    kind: String,
    is_error: bool,
    preview_chars: usize,
    text: String,
}

fn rows(conn: &Connection, session: &str) -> Vec<Row> {
    let mut stmt = conn
        .prepare(
            "SELECT id, event_type, is_error, content, full_len FROM events
             WHERE session_id = ?1 ORDER BY seq",
        )
        .unwrap();
    let rows = stmt.query_map([session], |r| {
        let content: String = r.get(3)?;
        let row = Row {
            id: r.get(0)?,
            kind: r.get(1)?,
            is_error: r.get(2)?,
            preview_chars: content.chars().count(),
            text: store::full_text(conn, r.get(0)?).unwrap().unwrap(),
        };
        assert_eq!(r.get::<_, i64>(4)?, row.text.chars().count() as i64);
        Ok(row)
    });
    rows.unwrap().collect::<rusqlite::Result<_>>().unwrap()
}

fn check(name: &str, case: Case) {
    let root = std::env::temp_dir().join(format!("palinex_full_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    let mut conn = memory_db();
    let scan = |conn: &mut Connection| {
        let mut summary = ScanSummary::default();
        (case.index)(conn, &root, &mut summary).unwrap();
        assert!(summary.errors.is_empty(), "{:?}", summary.errors);
        summary.sessions_indexed
    };

    (case.write)(&root, false);
    assert!(scan(&mut conn) > 0);
    let first = rows(&conn, case.session);
    let of = |kind: &str| -> Vec<&Row> { first.iter().filter(|r| r.kind == kind).collect() };
    assert!(
        of("message").iter().any(|r| r.text == long("question")),
        "the complete message"
    );
    assert_eq!(of("thinking").len(), 1);
    assert_eq!(of("thinking")[0].text, long("thinking"));
    let (calls, results) = (of("tool_use"), of("tool_result"));
    assert_eq!((calls.len(), results.len()), (2, 2));
    assert_eq!(
        serde_json::from_str::<Value>(&calls[0].text).unwrap(),
        args(),
        "the complete edit"
    );
    assert_eq!(results[0].text, long("output"));
    assert_eq!((results[0].is_error, results[1].is_error), (false, true));
    assert_eq!(results[1].text, FAILURE);
    let pairs: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM events a JOIN events b USING (session_id, tool_call_id)
             WHERE session_id = ?1 AND a.event_type = 'tool_use' AND b.event_type = 'tool_result'",
            [case.session],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(pairs, 2, "each result names its call");
    for row in &first {
        let limit = if row.kind == "message" { 16_000 } else { 4_000 };
        assert!(row.preview_chars <= limit, "{} preview", row.kind);
    }
    let failed: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM tool_calls WHERE session_id = ?1 AND is_error = 1",
            [case.session],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(failed, 1);
    let (cwd, reason, parent): (Option<String>, Option<String>, Option<(String, String)>) = conn
        .query_row(
            "SELECT cwd, project_missing_reason, parent_session_id, parent_kind
             FROM sessions WHERE id = ?1",
            [case.session],
            |r| {
                let (id, kind): (Option<String>, Option<String>) = (r.get(2)?, r.get(3)?);
                Ok((r.get(0)?, r.get(1)?, id.zip(kind)))
            },
        )
        .unwrap();
    assert_eq!(cwd.as_deref(), Some("/work/demo"));
    assert_eq!(reason, None);
    let expected = case.parent.map(|(id, kind)| (id.into(), kind.into()));
    assert_eq!(parent, expected);

    assert_eq!(scan(&mut conn), 0, "an unchanged log is not read again");
    conn.execute("DELETE FROM file_index", []).unwrap();
    assert!(scan(&mut conn) > 0);
    assert_eq!(rows(&conn, case.session), first, "same rows, same ids");

    (case.write)(&root, true);
    // Databases can keep their size and time in a test this fast.
    conn.execute("DELETE FROM file_index WHERE file_path NOT LIKE '%#%'", [])
        .unwrap();
    assert!(scan(&mut conn) > 0);
    let more = rows(&conn, case.session);
    assert_eq!(more[..first.len()], first[..], "old rows keep their ids");
    assert_eq!(more.len(), first.len() + 1);
    assert_eq!(more.last().unwrap().text, "Done");
    let _ = std::fs::remove_dir_all(&root);
}

fn write_lines(path: PathBuf, lines: &[Value]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    std::fs::write(path, text).unwrap();
}

fn open(path: PathBuf) -> Connection {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    Connection::open(path).unwrap()
}

#[test]
fn claude() {
    check(
        "claude",
        Case {
            // The log of a subagent, which names the session that started it.
            session: "claude:s1:subagent:agent-a1",
            parent: Some(("claude:s1", "subagent")),
            index: super::claude::index_claude_dir,
            write: |root, more| {
                let line = |i: usize, role: &str, content: Value| {
                    json!({"type": role, "sessionId": "s1", "cwd": "/work/demo",
                           "timestamp": TIMES[i], "uuid": i.to_string(), "gitBranch": "topic",
                           "message": {"role": role, "content": content}})
                };
                let result = |id: &str, failed: bool, text: String| {
                    json!([{"type": "tool_result", "tool_use_id": id, "is_error": failed,
                            "content": [{"type": "text", "text": text}]}])
                };
                let mut lines = vec![
                    line(0, "user", json!(long("question"))),
                    line(
                        1,
                        "assistant",
                        json!([{"type": "thinking", "thinking": long("thinking")},
                               {"type": "tool_use", "id": "c1", "name": "Edit", "input": args()}]),
                    ),
                    line(2, "user", result("c1", false, long("output"))),
                    line(
                        3,
                        "assistant",
                        json!([{"type": "tool_use", "id": "c2", "name": "Read", "input": {}}]),
                    ),
                    line(4, "user", result("c2", true, FAILURE.into())),
                ];
                if more {
                    let done = json!([{"type": "text", "text": "Done"}]);
                    lines.push(line(5, "assistant", done));
                }
                write_lines(root.join("-work-demo/s1/subagents/agent-a1.jsonl"), &lines);
            },
        },
    );
}

#[test]
fn codex() {
    const PARENT: &str = "11111111-1111-1111-1111-111111111111";
    check(
        "codex",
        Case {
            session: "codex:rollout-b-22222222-2222-2222-2222-222222222222",
            parent: Some((
                "codex:rollout-a-11111111-1111-1111-1111-111111111111",
                "subagent",
            )),
            index: super::codex::index_codex_dir,
            write: |root, more| {
                let item = |i: usize, payload: Value| json!({"type": "response_item", "timestamp": TIMES[i], "payload": payload});
                let message = |i: usize, role: &str, text: &str| {
                    item(
                        i,
                        json!({"type": "message", "role": role,
                               "content": [{"type": "text", "text": text}]}),
                    )
                };
                let meta = |parent: Value| {
                    json!({"type": "session_meta", "timestamp": TIMES[0], "payload": {
                        "cwd": "/work/demo", "parent_thread_id": parent,
                        "git": {"branch": "topic", "commit_hash": "abc"}}})
                };
                write_lines(
                    root.join(format!("rollout-a-{PARENT}.jsonl")),
                    &[meta(Value::Null), message(0, "user", "Start")],
                );
                let mut lines = vec![
                    meta(json!(PARENT)),
                    message(0, "user", &long("question")),
                    item(
                        1,
                        json!({"type": "reasoning",
                               "summary": [{"type": "summary_text", "text": long("thinking")}]}),
                    ),
                    item(
                        1,
                        json!({"type": "function_call", "name": "apply_patch", "call_id": "c1",
                               "arguments": args().to_string()}),
                    ),
                    item(
                        2,
                        json!({"type": "function_call_output", "call_id": "c1",
                               "output": [{"type": "input_text", "text": long("output")}]}),
                    ),
                    item(
                        3,
                        json!({"type": "function_call", "name": "read", "call_id": "c2",
                               "arguments": "{}"}),
                    ),
                    item(
                        4,
                        json!({"type": "function_call_output", "call_id": "c2",
                               "status": "failed", "output": FAILURE}),
                    ),
                ];
                if more {
                    lines.push(message(5, "assistant", "Done"));
                }
                write_lines(
                    root.join("rollout-b-22222222-2222-2222-2222-222222222222.jsonl"),
                    &lines,
                );
            },
        },
    );
}

#[test]
fn gemini() {
    check(
        "gemini",
        Case {
            session: "gemini:s1",
            parent: None,
            index: super::gemini::index_gemini_dir,
            write: |root, more| {
                let call = |id: &str, args: Value, status: &str, response: Value| {
                    json!({"id": id, "name": "write_file", "args": args, "status": status,
                           "result": [{"functionResponse": {"id": id, "response": response}}]})
                };
                let calls = [
                    call("c1", args(), "success", json!({"output": long("output")})),
                    call("c2", json!({}), "error", json!({"error": FAILURE})),
                ];
                let mut lines = vec![
                    json!({"sessionId": "s1", "cwd": "/work/demo", "startTime": TIMES[0]}),
                    json!({"type": "user", "timestamp": TIMES[0],
                           "content": [{"text": long("question")}]}),
                    json!({"type": "gemini", "timestamp": TIMES[1], "content": "",
                           "thoughts": [{"description": long("thinking")}], "toolCalls": calls}),
                ];
                if more {
                    lines.push(json!({"type": "gemini", "timestamp": TIMES[5], "content": "Done"}));
                }
                write_lines(root.join("demo/chats/session.jsonl"), &lines);
            },
        },
    );
}

#[test]
fn copilot() {
    check(
        "copilot",
        Case {
            session: "copilot:s1",
            parent: None,
            index: super::copilot_cli::index_copilot_dir,
            write: |root, more| {
                let line = |i: usize, kind: &str, data: Value| json!({"type": kind, "timestamp": TIMES[i], "data": data});
                let start = |i: usize, id: &str, args: Value| {
                    let data = json!({"toolCallId": id, "toolName": "edit", "arguments": args});
                    line(i, "tool.execution_start", data)
                };
                let mut lines = vec![
                    line(
                        0,
                        "session.start",
                        json!({"context": {"cwd": "/work/demo", "branch": "topic"}}),
                    ),
                    line(0, "user.message", json!({"content": long("question")})),
                    line(1, "assistant.turn_start", json!({"turnId": "0"})),
                    line(
                        1,
                        "assistant.message",
                        json!({"content": "", "reasoningText": long("thinking")}),
                    ),
                    start(1, "c1", args()),
                    line(
                        2,
                        "tool.execution_complete",
                        json!({"toolCallId": "c1", "success": true,
                               "result": {"content": long("output")}}),
                    ),
                    start(3, "c2", json!({})),
                    line(
                        4,
                        "tool.execution_complete",
                        json!({"toolCallId": "c2", "success": false,
                               "error": {"message": FAILURE}}),
                    ),
                ];
                if more {
                    lines.push(line(5, "assistant.message", json!({"content": "Done"})));
                }
                write_lines(root.join("s1/events.jsonl"), &lines);
            },
        },
    );
}

#[test]
fn antigravity() {
    check(
        "antigravity",
        Case {
            session: "antigravity:s1",
            parent: Some(("antigravity:s0", "subagent")),
            index: |conn, root, summary| {
                let brain = root.join("antigravity").join("brain");
                super::antigravity::index_antigravity_dir(conn, &brain, summary)
            },
            write: |root, more| {
                let app = root.join("antigravity");
                if !more {
                    open(app.join("conversation_summaries.db"))
                        .execute_batch(
                            "CREATE TABLE conversation_summaries (conversation_id TEXT,
                                 title TEXT, preview TEXT, workspace_uris TEXT,
                                 parent_conversation_id TEXT);
                             INSERT INTO conversation_summaries VALUES
                                 ('s1', 'Title', '', '[\"file:///work/demo\"]', 's0');",
                        )
                        .unwrap();
                }
                let line = |i: usize, kind: &str, extra: Value| {
                    let mut line = json!({"step_index": i, "type": kind, "status": "DONE",
                                          "source": "USER_EXPLICIT", "created_at": TIMES[i]});
                    for (key, value) in extra.as_object().unwrap() {
                        line[key] = value.clone();
                    }
                    line
                };
                let mut lines = vec![
                    line(0, "USER_INPUT", json!({"content": long("question")})),
                    line(
                        1,
                        "PLANNER_RESPONSE",
                        json!({"thinking": long("thinking"),
                               "tool_calls": [{"name": "write_to_file", "args": args()}]}),
                    ),
                    line(2, "CODE_ACTION", json!({"content": long("output")})),
                    line(
                        3,
                        "PLANNER_RESPONSE",
                        json!({"tool_calls": [{"name": "run_command", "args": {}}]}),
                    ),
                    line(4, "RUN_COMMAND", json!({"error": FAILURE})),
                    line(4, "CHECKPOINT", json!({"content": "hidden"})),
                ];
                if more {
                    lines.push(line(5, "PLANNER_RESPONSE", json!({"content": "Done"})));
                }
                let logs = app.join("brain/s1/.system_generated/logs");
                write_lines(logs.join("transcript_full.jsonl"), &lines);
                // The other file has the same steps with long texts cut.
                for line in &mut lines {
                    if line["content"].is_string() {
                        line["content"] = json!("cut");
                    }
                }
                write_lines(logs.join("transcript.jsonl"), &lines);
            },
        },
    );
}

#[test]
fn pi() {
    check(
        "pi",
        Case {
            session: "pi:s1",
            parent: Some(("pi:s0", "fork")),
            index: super::pi::index_pi_dir,
            write: |root, more| {
                let line = |i: usize, message: Value| {
                    json!({"type": "message", "id": format!("m{i}"), "timestamp": TIMES[i],
                           "parentId": i.checked_sub(1).map(|p| format!("m{p}")),
                           "message": message})
                };
                let result = |id: &str, failed: bool, text: String| {
                    json!({"role": "toolResult", "toolCallId": id, "isError": failed,
                           "content": [{"type": "text", "text": text}]})
                };
                let mut lines = vec![
                    json!({"type": "session", "id": "s1", "cwd": "/work/demo",
                           "timestamp": TIMES[0], "parentSession": "/logs/2026-06-30_s0.jsonl"}),
                    line(0, json!({"role": "user", "content": long("question")})),
                    line(
                        1,
                        json!({"role": "assistant", "content": [
                            {"type": "thinking", "thinking": long("thinking")},
                            {"type": "toolCall", "id": "c1", "name": "edit",
                             "arguments": args()}]}),
                    ),
                    line(2, result("c1", false, long("output"))),
                    line(
                        3,
                        json!({"role": "assistant", "content": [
                            {"type": "toolCall", "id": "c2", "name": "read", "arguments": {}}]}),
                    ),
                    line(4, result("c2", true, FAILURE.into())),
                ];
                if more {
                    let done = json!([{"type": "text", "text": "Done"}]);
                    lines.push(line(5, json!({"role": "assistant", "content": done})));
                }
                write_lines(root.join("demo/2026-07-01_s1.jsonl"), &lines);
            },
        },
    );
}

#[test]
fn hermes() {
    check(
        "hermes",
        Case {
            session: "hermes:s1",
            parent: Some(("hermes:s0", "subagent")),
            index: super::hermes::index_hermes_dir,
            write: |root, more| {
                let db = open(root.join("state.db"));
                let add = |role: &str,
                           text: &str,
                           thinking: Option<String>,
                           calls: Value,
                           id: Option<&str>,
                           failed: bool| {
                    let calls = calls.is_array().then(|| calls.to_string());
                    let status = failed.then_some("error");
                    db.execute(
                        "INSERT INTO messages (session_id, role, content, reasoning, tool_calls,
                             tool_call_id, status, timestamp)
                         VALUES ('s1', ?1, ?2, ?3, ?4, ?5, ?6, 1782900000.5)",
                        params![role, text, thinking, calls, id, status],
                    )
                    .unwrap();
                };
                if more {
                    add("assistant", "Done", None, Value::Null, None, false);
                    return;
                }
                db.execute_batch(
                    "CREATE TABLE sessions (id TEXT, title TEXT, cwd TEXT, parent_session_id TEXT);
                     CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT,
                         content TEXT, reasoning TEXT, tool_calls TEXT, tool_call_id TEXT,
                         status TEXT, timestamp REAL);
                     INSERT INTO sessions VALUES ('s1', 'Title', '/work/demo', 's0');",
                )
                .unwrap();
                let call = |id: &str, args: Value| {
                    json!([{"id": id, "type": "function",
                            "function": {"name": "edit", "arguments": args.to_string()}}])
                };
                let (c1, c2) = (call("c1", args()), call("c2", json!({})));
                add("user", &long("question"), None, Value::Null, None, false);
                add("assistant", "", Some(long("thinking")), c1, None, false);
                add(
                    "tool",
                    &long("output"),
                    None,
                    Value::Null,
                    Some("c1"),
                    false,
                );
                add("assistant", "", None, c2, None, false);
                add("tool", FAILURE, None, Value::Null, Some("c2"), true);
            },
        },
    );
}

#[test]
fn dsh() {
    check(
        "dsh",
        Case {
            session: "dsh:s1",
            parent: Some(("dsh:s0", "subagent")),
            index: super::deepseek_dsh::index_dsh_dir,
            write: |root, more| {
                let line = |i: usize, kind: &str, data: Value| json!({"type": kind, "seq": i, "time": START + i as i64 * 1000, "data": data});
                let reply = |i: usize, content: Value| {
                    let message = json!({"role": "assistant", "content": content});
                    line(i, "assistant/message", json!({"message": message}))
                };
                let call = |id: &str, args: Value| {
                    json!({"type": "tool-call", "id": id, "name": "edit",
                           "arguments": args.to_string()})
                };
                // DSH repeats each call in a record of its own.
                let again = |i: usize, id: &str, args: Value| {
                    let data = json!({"callId": id, "name": "edit", "arguments": args.to_string()});
                    line(i, "tool/call", data)
                };
                let result = |i: usize, id: &str, failed: bool, text: String| {
                    let message = json!({"role": "user", "id": format!("message-{i}"),
                                         "source": {"callId": id}, "isError": failed,
                                         "content": [{"type": "text", "text": text}]});
                    line(i, "tool/result", json!({"message": message}))
                };
                let question = json!([{"type": "text", "text": long("question")}]);
                let thinking = json!({"type": "reasoning", "text": long("thinking")});
                let mut lines = vec![
                    json!({"type": "session", "id": "s1", "cwd": "/work/demo", "createdAt": START,
                           "parentSession": "s0", "origin": "subagent"}),
                    line(
                        0,
                        "user/message",
                        json!({"message": {"role": "user", "content": question}}),
                    ),
                    line(1, "assistant/chunk", json!({"chunk": {"type": "text"}})),
                    json!({"type": "tool-call-chunks", "data": {"id": "c1", "name": "edit",
                           "args": ["{"]}}),
                    reply(1, json!([thinking, call("c1", args())])),
                    again(1, "c1", args()),
                    result(2, "c1", false, long("output")),
                    reply(3, json!([call("c2", json!({}))])),
                    again(3, "c2", json!({})),
                    result(4, "c2", true, FAILURE.into()),
                ];
                if more {
                    lines.push(reply(5, json!([{"type": "text", "text": "Done"}])));
                }
                write_lines(root.join("s1.jsonl"), &lines);
            },
        },
    );
}

#[test]
fn vibe() {
    check(
        "vibe",
        Case {
            session: "vibe:s1",
            parent: Some(("vibe:s0", "subagent")),
            index: super::mistral_vibe::index_vibe_dir,
            write: |root, more| {
                let folder = root.join("unified").join("s1");
                let write = |path: &str, value: Value| write_lines(folder.join(path), &[value]);
                let entry = |i: i64, kind: &str, extra: Value| {
                    let time = START + i * 1000;
                    let mut entry = json!({"id": format!("e{i}"), "type": kind,
                                           "createdAt": time, "updatedAt": time});
                    for (key, value) in extra.as_object().unwrap() {
                        entry[key] = value.clone();
                    }
                    entry
                };
                let message = |i: i64, role: &str, text: &str| {
                    let content = json!([{"type": "text", "text": text}]);
                    entry(i, "message", json!({"role": role, "content": content}))
                };
                let effect = |i: i64, args: Value, status: &str, text: &str| {
                    let output = json!({"content": [{"type": "text", "text": text}]});
                    entry(
                        i,
                        "effect",
                        json!({"detail": {"toolName": "edit", "input": args},
                               "state": {"status": status, "output": output}}),
                    )
                };
                let mut entries = vec![
                    message(0, "user", &long("question")),
                    entry(1, "reasoning", json!({"text": long("thinking")})),
                    effect(2, args(), "completed", &long("output")),
                    effect(3, json!({}), "failed", FAILURE),
                ];
                if more {
                    entries.push(message(5, "assistant", "Done"));
                    write(
                        "listing-summary.json",
                        json!({"entry": {"session": {"title": "T"}}}),
                    );
                }
                write("CURRENT", json!({"generation": "1"}));
                write(
                    "generations/1/manifest.json",
                    json!({"projection_state": {"chunks": ["a"]}}),
                );
                write(
                    "generations/1/runtime-state.json",
                    json!({"session_metadata": {"cwd": "/work/demo"},
                           "identity": {"parent_session_id": "s0"}}),
                );
                write("chunks/a.json", json!(entries));
            },
        },
    );
}

#[test]
fn cursor() {
    check(
        "cursor",
        Case {
            session: "cursor:s1",
            parent: Some(("cursor:s0", "subagent")),
            index: super::cursor::index_cursor_dir,
            write: |root, more| {
                let db = open(root.join("globalStorage").join("state.vscdb"));
                let add = |key: &str, value: Value| {
                    db.execute(
                        "INSERT INTO cursorDiskKV VALUES (?1, ?2)",
                        params![key, value.to_string()],
                    )
                    .unwrap();
                };
                let tool = |id: &str, args: Value, status: &str, outcome: (&str, String)| {
                    let mut tool = json!({"toolCallId": id, "name": "edit_file",
                                          "params": args.to_string(), "status": status});
                    tool[outcome.0] = json!(outcome.1);
                    tool
                };
                if more {
                    let done = json!({"type": 2, "text": "Done", "createdAt": START + 5000});
                    return add("bubbleId:s1:b5", done);
                }
                db.execute_batch("CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value TEXT);")
                    .unwrap();
                add(
                    "composerData:s1",
                    json!({"composerId": "s1", "name": "Title", "createdAt": START,
                           "workspaceIdentifier": {"id": "w", "uri": {"fsPath": "/work/demo"}},
                           "subagentInfo": {"parentComposerId": "s0"}}),
                );
                add(
                    "bubbleId:s1:b1",
                    json!({"type": 1, "text": long("question"), "createdAt": START}),
                );
                add(
                    "bubbleId:s1:b2",
                    json!({"type": 2, "text": "", "createdAt": START + 1000,
                           "thinking": {"text": long("thinking")},
                           "toolFormerData":
                               tool("c1", args(), "completed", ("result", long("output")))}),
                );
                add(
                    "bubbleId:s1:b3",
                    json!({"type": 2, "text": "", "createdAt": START + 2000,
                           "toolFormerData":
                               tool("c2", json!({}), "error", ("error", FAILURE.into()))}),
                );
            },
        },
    );
}

#[test]
fn opencode() {
    check(
        "opencode",
        Case {
            session: "opencode:s1",
            parent: Some(("opencode:s0", "subagent")),
            index: super::opencode::index_opencode_dir,
            write: |root, more| {
                let db = open(root.join("opencode.db"));
                let message = |i: i64, role: &str, parts: &[Value]| {
                    let time = START + i * 1000;
                    db.execute(
                        "INSERT INTO message VALUES (?1, 's1', ?2, ?2, ?3)",
                        params![format!("m{i}"), time, json!({"role": role}).to_string()],
                    )
                    .unwrap();
                    for (n, part) in parts.iter().enumerate() {
                        db.execute(
                            "INSERT INTO part VALUES (?1, ?2, 's1', ?3, ?3, ?4)",
                            params![format!("p{i}-{n}"), format!("m{i}"), time, part.to_string()],
                        )
                        .unwrap();
                    }
                };
                let text = |kind: &str, text: &str| json!({"type": kind, "text": text});
                if more {
                    return message(5, "assistant", &[text("text", "Done")]);
                }
                db.execute_batch(
                    "CREATE TABLE session (id TEXT, title TEXT, directory TEXT, parent_id TEXT,
                         time_created INTEGER, time_updated INTEGER);
                     CREATE TABLE message (id TEXT, session_id TEXT, time_created INTEGER,
                         time_updated INTEGER, data TEXT);
                     CREATE TABLE part (id TEXT, message_id TEXT, session_id TEXT,
                         time_created INTEGER, time_updated INTEGER, data TEXT);
                     INSERT INTO session VALUES ('s1', 'Title', '/work/demo', 's0', 1, 1);",
                )
                .unwrap();
                let done =
                    json!({"status": "completed", "input": args(), "output": long("output")});
                let failed = json!({"status": "error", "input": {}, "error": FAILURE});
                message(0, "user", &[text("text", &long("question"))]);
                message(
                    1,
                    "assistant",
                    &[
                        text("reasoning", &long("thinking")),
                        json!({"type": "tool", "tool": "edit", "state": done}),
                        json!({"type": "tool", "tool": "read", "state": failed}),
                    ],
                );
            },
        },
    );
}

fn tokens(conn: &Connection) -> (i64, i64, i64, i64) {
    conn.query_row(
        "SELECT SUM(input_tokens), SUM(output_tokens), SUM(cache_read_tokens),
                SUM(cache_write_tokens) FROM events",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
    .unwrap()
}

#[test]
fn copilot_counts_the_output_of_a_reply_once() {
    let root = std::env::temp_dir().join(format!("palinex_copilot_usage_{}", std::process::id()));
    let usage = json!({"inputTokens": 100, "outputTokens": 12, "cacheReadTokens": 60,
                       "cacheWriteTokens": 10});
    write_lines(
        root.join("s1/events.jsonl"),
        &[
            json!({"type": "session.start", "timestamp": TIMES[0],
                   "data": {"selectedModel": "gpt-5"}}),
            json!({"type": "user.message", "timestamp": TIMES[0], "data": {"content": "Go"}}),
            json!({"type": "assistant.message", "timestamp": TIMES[1],
                   "data": {"content": "Done", "outputTokens": 5}}),
            json!({"type": "session.shutdown", "timestamp": TIMES[2],
                   "data": {"modelMetrics": {"gpt-5": {"usage": usage}}}}),
        ],
    );
    let mut conn = memory_db();
    super::copilot_cli::index_copilot_dir(&mut conn, &root, &mut ScanSummary::default()).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(tokens(&conn), (30, 12, 60, 10));
}

#[test]
fn dsh_counts_a_reply_without_text_and_not_the_copy_in_a_fork() {
    let root = std::env::temp_dir().join(format!("palinex_dsh_usage_{}", std::process::id()));
    let reply = |time: i64| {
        let content = json!([{"type": "reasoning", "text": "Hm"}]);
        json!({"type": "assistant/message", "time": START + time, "data": {
            "message": {"role": "assistant", "content": content},
            "usage": {"inputTokens": 10, "outputTokens": 2}}})
    };
    write_lines(
        root.join("fork.jsonl"),
        &[
            json!({"type": "session", "id": "fork", "createdAt": START + 5000, "cwd": "/work/demo",
                   "isSeeded": true, "parentSession": "first"}),
            reply(0),
            json!({"type": "session/end-seed", "time": START + 5000, "data": {"inherited": true}}),
            reply(6000),
        ],
    );
    // A session that was opened and never used.
    write_lines(
        root.join("empty.jsonl"),
        &[json!({"type": "session", "id": "empty", "createdAt": START})],
    );
    let mut conn = memory_db();
    let mut summary = ScanSummary::default();
    super::deepseek_dsh::index_dsh_dir(&mut conn, &root, &mut summary).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    assert!(summary.errors.is_empty(), "{:?}", summary.errors);
    assert_eq!(tokens(&conn), (10, 2, 0, 0));
}

#[test]
fn gemini_finds_the_project_behind_a_folder_hash() {
    let home = std::env::temp_dir().join(format!("palinex_gemini_hash_{}", std::process::id()));
    // SHA-256 of `/work/demo`.
    let hash = "111b1182b4b056ca80f7335964bf62c7940d4990fccce4f5b91db3170297fb04";
    let line = json!({"type": "user", "content": "Go", "timestamp": TIMES[0]});
    for folder in [hash, &"0".repeat(64)] {
        write_lines(
            home.join("tmp").join(folder).join("chats/one.jsonl"),
            &[json!({"sessionId": &folder[..4]}), line.clone()],
        );
    }
    let known = json!({"projects": {"/work/demo": "demo"}}).to_string();
    std::fs::write(home.join("projects.json"), known).unwrap();
    let mut conn = memory_db();
    super::gemini::index_gemini_dir(&mut conn, &home.join("tmp"), &mut ScanSummary::default())
        .unwrap();
    let _ = std::fs::remove_dir_all(&home);
    let found = |id: &str| -> (Option<String>, Option<String>) {
        conn.query_row(
            "SELECT cwd, project_missing_reason FROM sessions WHERE id = ?1",
            [format!("gemini:{id}")],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };
    assert_eq!(found(&hash[..4]), (Some("/work/demo".into()), None));
    assert_eq!(found("0000"), (None, Some("unknown_folder_hash".into())));
}

#[test]
fn hermes_counts_the_total_of_a_session() {
    let root = std::env::temp_dir().join(format!("palinex_hermes_usage_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    open(root.join("state.db"))
        .execute_batch(
            "CREATE TABLE sessions (id TEXT, model TEXT, input_tokens INTEGER,
                 output_tokens INTEGER, cache_read_tokens INTEGER, cache_write_tokens INTEGER);
             CREATE TABLE messages (id INTEGER PRIMARY KEY, session_id TEXT, role TEXT,
                 content TEXT, timestamp REAL);
             INSERT INTO sessions VALUES ('s1', 'gpt-5', 10, 2, 30, 4);
             INSERT INTO messages VALUES (1, 's1', 'user', 'Go', 1782900000.5);",
        )
        .unwrap();
    let mut conn = memory_db();
    super::hermes::index_hermes_dir(&mut conn, &root, &mut ScanSummary::default()).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(tokens(&conn), (10, 2, 30, 4));
}

#[test]
fn restoring_a_project_reads_its_session_in_a_shared_database_again() {
    let conn = &mut memory_db();
    conn.execute_batch(include_str!("../../migrations/016_removed_projects.sql"))
        .unwrap();
    for key in ["/db/state.db", "/db/state.db#a", "/db/other.db#a"] {
        mark_fingerprint_indexed(conn, key, "cursor", 1, 1).unwrap();
    }
    conn.execute_batch(
        "INSERT INTO removed_projects (root_key, name, root_path, removed_at)
             VALUES ('/work/demo', 'demo', '/work/demo', 'x');
         INSERT INTO removed_project_files (root_key, file_path)
             VALUES ('/work/demo', '/db/state.db');",
    )
    .unwrap();
    crate::removed_projects::restore(conn, "/work/demo").unwrap();
    let left: String = conn
        .query_row("SELECT group_concat(file_path) FROM file_index", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(left, "/db/other.db#a");
}

fn save(conn: &mut Connection, session: &ParsedSession) -> Vec<(i64, String)> {
    persist_parsed_session(conn, session.clone(), &mut ScanSummary::default()).unwrap();
    let rows = rows(conn, &session.id);
    rows.into_iter().map(|r| (r.id, r.text)).collect()
}

#[test]
fn only_a_changed_event_gets_a_new_row() {
    let conn = &mut memory_db();
    let mut session = ParsedSession::new("s1", "pi");
    session.cwd = Some("/work/demo".into());
    for (seq, text) in ["Go", "One", "Two"].iter().enumerate() {
        let event = ParsedEvent::new(seq as i64, "assistant", "message", *text);
        session.events.push(event);
    }
    let first = save(conn, &session);

    // Tokens that arrive late change the row in place.
    session.events[1].output_tokens = 7;
    assert_eq!(save(conn, &session), first);
    assert_eq!(tokens(conn).1, 7);

    // The preview of both long texts is the same.
    session.events[2].content = format!("{}1", long("x"));
    let second = save(conn, &session);
    assert_eq!(second[..2], first[..2]);
    session.events[2].content = format!("{}2", long("x"));
    let third = save(conn, &session);
    assert_eq!(third[..2], first[..2]);
    assert!(third[2].1.ends_with("ends2"));
    assert_ne!(third[2].0, second[2].0);

    session.events.pop();
    assert_eq!(save(conn, &session), first[..2]);
    let bodies: i64 = conn
        .query_row("SELECT COUNT(*) FROM event_bodies", [], |r| r.get(0))
        .unwrap();
    assert_eq!(bodies, 0, "a full text goes away with its event");
}

#[test]
fn a_cut_edit_names_its_file_in_the_session() {
    let conn = &mut memory_db();
    let mut session = ParsedSession::new("s1", "pi");
    session.cwd = Some("/work/demo".into());
    let call = |seq, tool: &str, arguments: String| {
        let mut event = ParsedEvent::new(seq, "assistant", "tool_use", arguments);
        event.tool_name = Some(tool.into());
        event
    };
    let text = "x".repeat(9_000);
    session.events = vec![
        call(
            0,
            "edit",
            format!(r#"{{"old":"{text}","path":"src/a.rs"}}"#),
        ),
        call(
            1,
            "write",
            format!(r#"{{"path":"b.rs","content":"{text}"}}"#),
        ),
        call(
            2,
            "bash",
            format!(r#"{{"command":"{text}","path":"c.rs"}}"#),
        ),
        call(3, "edit", r#"{"old":"x","path":"d.rs"}"#.into()),
        call(4, "edit", format!(r#"{{"old":"{text}"}}"#)),
    ];
    save(conn, &session);
    let id: String = conn
        .query_row("SELECT id FROM sessions", [], |r| r.get(0))
        .unwrap();
    let detail = crate::analytics::get_session_detail(conn, &id)
        .unwrap()
        .unwrap();
    let files: Vec<_> = detail
        .events
        .iter()
        .map(|e| e.target_path.as_deref())
        .collect();
    assert_eq!(files, [Some("src/a.rs"), None, None, None, None]);
}

#[test]
fn an_index_of_an_older_version_gets_the_full_text_in_the_same_row() {
    let conn = &mut memory_db();
    let mut session = ParsedSession::new("s1", "pi");
    session.cwd = Some("/work/demo".into());
    let event = ParsedEvent::new(0, "user", "message", long("x"));
    session.events.push(event);
    let first = save(conn, &session);
    conn.execute_batch("DELETE FROM event_bodies; UPDATE events SET full_len = NULL;")
        .unwrap();
    assert_eq!(save(conn, &session), first);
}

#[test]
fn the_branch_in_the_log_wins_over_the_repository() {
    let repo = std::env::temp_dir().join(format!("palinex_git_source_{}", std::process::id()));
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    std::fs::write(repo.join(".git/HEAD"), "ref: refs/heads/now\n").unwrap();
    let conn = &mut memory_db();
    let mut branch_of = |id: &str, time: String, logged: Option<&str>| {
        let mut session = ParsedSession::new(id, "pi");
        session.cwd = Some(repo.to_string_lossy().into_owned());
        session.git_branch = logged.map(str::to_string);
        let mut event = ParsedEvent::new(0, "user", "message", "Go");
        event.timestamp = Some(time);
        session.events.push(event);
        save(conn, &session);
        conn.query_row(
            "SELECT git_branch, git_source FROM sessions WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
    };
    let found = |branch: &str, source: &str| (Some(branch.to_string()), Some(source.to_string()));
    let now = Utc::now().to_rfc3339();
    let logged: (Option<String>, Option<String>) = branch_of("a", now.clone(), Some("then"));
    assert_eq!(logged, found("then", "logged"));
    assert_eq!(branch_of("b", now, None), found("now", "observed"));
    // The repository may have had another branch when this session ran.
    assert_eq!(branch_of("c", TIMES[0].to_string(), None), (None, None));
    let _ = std::fs::remove_dir_all(&repo);
}
