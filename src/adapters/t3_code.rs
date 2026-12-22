//! T3 Code runs other agents. Their own logs have the tokens, so T3 Code is
//! not an agent here. It adds what only it knows to the sessions of those
//! agents: threads, titles, branches, and which text the user typed.

use std::collections::HashMap;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::Value;

use super::{open_external_sqlite_readonly, table_exists, title, ParsedEvent};

// ---- Threads ----

/// Save the threads of T3 Code, then add them to the sessions. A scan writes
/// sessions from the logs again, so this runs after every scan.
pub fn sync(conn: &mut Connection, home: &Path) -> Result<()> {
    let database = home.join(".t3").join("userdata").join("statev2.sqlite");
    let saved = if database.is_file() {
        save_threads(conn, &database)
    } else {
        Ok(())
    };
    // Threads from earlier scans still count when T3 Code cannot be read.
    apply_threads(conn)?;
    saved
}

/// When the engine last read T3 Code, and how many sessions there were.
#[derive(Default)]
pub struct LastRead(Option<(Instant, i64)>);

/// Add the threads again after a live change, which writes sessions from their
/// logs. The database of T3 Code is large, so it is read for a new session and
/// otherwise not more than once in 30 seconds.
pub fn sync_live(conn: &mut Connection, home: &Path, last: &mut LastRead) -> Result<()> {
    const PAUSE: Duration = Duration::from_secs(30);
    let sessions = conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?;
    if last
        .0
        .is_some_and(|(at, known)| known == sessions && at.elapsed() < PAUSE)
    {
        return apply_threads(conn);
    }
    last.0 = Some((Instant::now(), sessions));
    sync(conn, home)
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().map(str::trim).filter(|s| !s.is_empty())
}

fn json(raw: Option<String>) -> Value {
    raw.and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or(Value::Null)
}

/// Links to pull requests, without the copy of the pull request itself.
fn pull_requests(thread: &Value) -> Option<String> {
    let links: Vec<Value> = thread["pullRequests"]
        .as_array()?
        .iter()
        .map(|link| {
            let mut link = link.clone();
            if let Some(fields) = link.as_object_mut() {
                fields.remove("snapshot");
                fields.remove("stack");
            }
            link
        })
        .collect();
    (!links.is_empty()).then(|| Value::Array(links).to_string())
}

/// The id that the agent itself uses for a session of Palinex.
fn native_id(session: &str) -> Option<&str> {
    let (agent, id) = session.split_once(':')?;
    match agent {
        // Codex sessions have the name of the log, which ends with the id.
        "codex" => id.get(id.len().checked_sub(36)?..),
        _ => Some(id),
    }
}

fn save_threads(conn: &mut Connection, database: &Path) -> Result<()> {
    let t3 = open_external_sqlite_readonly(database)?;
    for table in ["threads", "provider_threads", "runs", "checkpoints"] {
        if !table_exists(&t3, &format!("orchestration_v2_projection_{table}"))? {
            return Ok(());
        }
    }

    let mut known: HashMap<String, String> = HashMap::new();
    let mut stmt = conn.prepare("SELECT id FROM sessions")?;
    for id in stmt.query_map([], |r| r.get::<_, String>(0))? {
        let id = id?;
        if let Some(native) = native_id(&id) {
            known.insert(native.to_string(), id.clone());
        }
    }
    drop(stmt);

    let mut session_of: HashMap<String, String> = HashMap::new();
    let mut threads: HashMap<String, Vec<String>> = HashMap::new();
    let mut stmt = t3.prepare(
        "SELECT provider_thread_id, thread_id, payload_json
         FROM orchestration_v2_projection_provider_threads
         WHERE thread_id IS NOT NULL
         ORDER BY first_run_ordinal IS NULL, first_run_ordinal, rowid",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let (id, thread): (String, String) = (row.get(0)?, row.get(1)?);
        let native = json(row.get(2)?);
        let session = text(&native["nativeThreadRef"]["nativeId"]).and_then(|id| known.get(id));
        if let Some(session) = session {
            session_of.insert(id, session.clone());
            let sessions = threads.entry(thread).or_default();
            if !sessions.contains(session) {
                sessions.push(session.clone());
            }
        }
    }

    let tx = conn.transaction()?;
    for (thread, sessions) in &threads {
        let found = t3
            .query_row(
                "SELECT title, created_at, updated_at, payload_json
                 FROM orchestration_v2_projection_threads WHERE thread_id = ?1",
                [thread],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                    ))
                },
            )
            .optional()?;
        let Some((name, created_at, updated_at, payload)) = found else {
            continue;
        };
        let payload = json(payload);
        let name = name
            .filter(|name| name.trim() != "New thread")
            .and_then(|name| title::readable(&name));
        let kind = text(&payload["lineage"]["relationshipToParent"])
            .filter(|kind| ["fork", "subagent"].contains(kind));
        tx.execute(
            "INSERT INTO app_threads (id, app, title, branch, parent_thread_id, parent_run_id,
                 parent_kind, pull_requests_json, created_at, updated_at)
             VALUES (?1, 't3_code', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
             ON CONFLICT(id) DO UPDATE SET
                 title = excluded.title, branch = excluded.branch,
                 parent_thread_id = excluded.parent_thread_id,
                 parent_run_id = excluded.parent_run_id, parent_kind = excluded.parent_kind,
                 pull_requests_json = excluded.pull_requests_json,
                 created_at = excluded.created_at, updated_at = excluded.updated_at",
            params![
                thread,
                name,
                text(&payload["branch"]),
                text(&payload["lineage"]["parentThreadId"]),
                text(&payload["forkedFrom"]["runId"]),
                kind,
                pull_requests(&payload),
                created_at,
                updated_at
            ],
        )?;
        tx.execute(
            "DELETE FROM app_thread_sessions WHERE thread_id = ?1",
            [thread],
        )?;
        for (position, session) in sessions.iter().enumerate() {
            tx.execute(
                "INSERT OR REPLACE INTO app_thread_sessions (session_id, thread_id, position)
                 VALUES (?1, ?2, ?3)",
                params![session, thread, position as i64],
            )?;
        }
        save_runs(&tx, &t3, thread, &session_of)?;
    }
    tx.commit()?;
    Ok(())
}

fn save_runs(
    conn: &Connection,
    t3: &Connection,
    thread: &str,
    session_of: &HashMap<String, String>,
) -> Result<()> {
    let mut stmt = t3.prepare_cached(
        "SELECT r.run_id, r.provider_thread_id, r.ordinal, r.status, r.requested_at,
                r.completed_at, r.payload_json, c.payload_json
         FROM orchestration_v2_projection_runs r
         LEFT JOIN orchestration_v2_projection_checkpoints c
             ON c.checkpoint_id = json_extract(r.payload_json, '$.checkpointId')
         WHERE r.thread_id = ?1",
    )?;
    let mut rows = stmt.query([thread])?;
    while let Some(row) = rows.next()? {
        let provider_thread: Option<String> = row.get(1)?;
        let run = json(row.get(6)?);
        let checkpoint = json(row.get(7)?);
        let files = checkpoint["files"].as_array().filter(|f| !f.is_empty());
        conn.execute(
            "INSERT OR REPLACE INTO app_thread_runs (id, thread_id, session_id, ordinal, status,
                 model, started_at, ended_at, checkpoint_ref, checkpoint_files_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                row.get::<_, String>(0)?,
                thread,
                provider_thread.and_then(|id| session_of.get(&id)),
                row.get::<_, Option<i64>>(2)?,
                row.get::<_, Option<String>>(3)?,
                text(&run["modelSelection"]["model"]),
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
                text(&checkpoint["ref"]),
                files.map(|files| Value::from(files.clone()).to_string()),
            ],
        )?;
    }
    Ok(())
}

/// The log of the agent wins for branches and parents. T3 Code wins for
/// titles, because the user sees and edits them there.
fn apply_threads(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(
        "UPDATE sessions SET title = t.title
         FROM app_thread_sessions l JOIN app_threads t ON t.id = l.thread_id
         WHERE l.session_id = sessions.id AND t.title IS NOT NULL
           AND sessions.title IS NOT t.title;

         UPDATE sessions SET git_branch = t.branch, git_source = 't3_code'
         FROM app_thread_sessions l JOIN app_threads t ON t.id = l.thread_id
         WHERE l.session_id = sessions.id AND t.branch IS NOT NULL
           AND (sessions.git_source IS NULL OR sessions.git_source = 't3_code');

         -- The first session of a thread is the parent of the later ones.
         UPDATE sessions SET parent_session_id = first.session_id, parent_kind = 'thread'
         FROM app_thread_sessions l
         JOIN app_thread_sessions first ON first.thread_id = l.thread_id AND first.position = 0
         JOIN sessions f ON f.id = first.session_id
         WHERE l.session_id = sessions.id AND l.position > 0
           AND (sessions.parent_session_id IS NULL OR sessions.parent_kind = 'thread')
           AND f.parent_session_id IS NOT sessions.id;

         -- A fork or subagent starts from the run that it came from.
         UPDATE sessions SET parent_session_id = link.parent, parent_kind = link.kind
         FROM (
             SELECT l.session_id AS child, t.parent_kind AS kind, COALESCE(
                 (SELECT r.session_id FROM app_thread_runs r WHERE r.id = t.parent_run_id),
                 (SELECT p.session_id FROM app_thread_sessions p
                  WHERE p.thread_id = t.parent_thread_id
                  ORDER BY p.position DESC LIMIT 1)) AS parent
             FROM app_threads t
             JOIN app_thread_sessions l ON l.thread_id = t.id AND l.position = 0
             WHERE t.parent_kind IS NOT NULL
         ) link
         WHERE link.child = sessions.id AND link.parent IS NOT NULL
           AND link.parent != link.child AND sessions.parent_session_id IS NULL;",
    )?;
    tx.commit()?;
    Ok(())
}

// ---- Text that T3 Code puts around a request ----

const HANDOFF: &str = "Context handoff (";
/// T3 Code also starts a message with one of these, but only before the mark.
const NOTES: [&str; 4] = [
    "Note: the T3 server restarted, and",
    "Note: the agent runtime process exited, and",
    "Note: Stop on this thread also stopped",
    "You are in a side chat beside the main thread.",
];
/// Stands between the history of a thread and what the user typed.
const REQUEST_MARK: &str = "\n\nUser message:\n";
const ONLY_CONTEXT: &str = "<t3_code_context>";
const REQUEST_END: &str = "\n</user_request>\n\n<t3_code_context>\n";

/// T3 Code can also add each old message of a thread as a message of its own.
fn is_history(message: &str) -> bool {
    message.starts_with("[Historical ")
        && message
            .lines()
            .next()
            .is_some_and(|line| line.contains("; thread=") && line.contains("; item="))
}

/// Mark the text of T3 Code in a message. A message that has nothing else is
/// not a turn of the user or of the agent.
pub fn mark_context(event: &mut ParsedEvent) {
    let is_turn = event.role == "user" || (event.role == "assistant" && is_history(&event.content));
    if event.event_type != "message" || !is_turn {
        return;
    }
    if let Some(ordered) = request_first(&event.content) {
        if ordered.starts_with(ONLY_CONTEXT) {
            event.role = "developer".to_string();
        }
        event.content = ordered;
    }
}

/// A message with the words of the user first and the text of T3 Code after
/// them. `None` when T3 Code added nothing. A handoff can be longer than the
/// preview, so without this the request is not in the preview.
fn request_first(message: &str) -> Option<String> {
    let mut request = message.trim();
    let mut context: Vec<&str> = Vec::new();
    for tag in ["t3_code_instructions", "t3_code_orchestration_instructions"] {
        let close = format!("</{tag}>");
        if request.starts_with(&format!("<{tag}>")) {
            let end = request.find(&close)? + close.len();
            context.push(&request[..end]);
            request = request[end..].trim_start();
        }
    }
    let mut after = "";
    if let Some(inner) = request.strip_prefix("<user_request>") {
        if let Some(end) = inner.rfind("</user_request>") {
            request = inner[..end].trim();
            after = inner[end + "</user_request>".len()..].trim();
        }
    }
    let is_note = NOTES.iter().any(|note| request.starts_with(note));
    if request.starts_with(HANDOFF) || is_note {
        // The history can quote an older mark. The last one is the real one.
        match request.rsplit_once(REQUEST_MARK) {
            Some((history, typed)) => {
                context.push(history);
                request = typed.trim();
            }
            None if is_note => {}
            None => {
                context.push(request);
                request = "";
            }
        }
    } else if is_history(request) {
        context.push(request);
        request = "";
    }
    if context.is_empty() {
        return None;
    }
    if !after.is_empty() {
        context.push(after);
    }
    let context = context.join("\n\n");
    Some(if request.is_empty() {
        format!("{ONLY_CONTEXT}\n{context}\n</t3_code_context>")
    } else {
        format!("<user_request>\n{request}{REQUEST_END}{context}\n</t3_code_context>")
    })
}

/// What the user typed in a message from [`mark_context`].
pub fn typed_text(message: &str) -> &str {
    match message.split_once(REQUEST_END) {
        Some((request, _)) => request.trim_start_matches("<user_request>").trim_start(),
        None => message,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn marked(role: &str, text: &str) -> (String, String) {
        let mut event = ParsedEvent::new(0, role, "message", text);
        mark_context(&mut event);
        (event.role, event.content)
    }

    #[test]
    fn finds_the_id_of_the_agent() {
        let id = "0199aaaa-bbbb-7ccc-8ddd-eeeeeeeeeeee";
        let codex = format!("codex:rollout-2026-01-05T10-00-00-{id}");
        assert_eq!(native_id(&codex), Some(id));
        assert_eq!(native_id("codex:short"), None);
        assert_eq!(native_id("claude:one"), Some("one"));
    }

    #[test]
    fn the_request_comes_before_the_text_of_t3_code() {
        let handoff = "Context handoff (full_thread_summary):\nSelected 2 intact items.\n\n\
            [Historical user; message; thread=t; run=r; item=i]\nRevert it\n\nUser message:\nold";
        for wrapped in [
            format!("{handoff}\n\nUser message:\nFix it"),
            format!("<user_request>\n{handoff}\n\nUser message:\nFix it\n</user_request>"),
            "<t3_code_instructions>\nrules\n</t3_code_instructions>\n\n<user_request>\nFix it\n\
             </user_request>\n<runtime_info>x</runtime_info>"
                .to_string(),
            "Note: the T3 server restarted, and this work was cancelled:\n- a\n\nUser message:\nFix it"
                .to_string(),
        ] {
            let (role, content) = marked("user", &wrapped);
            assert_eq!(role, "user");
            assert_eq!(typed_text(&content), "Fix it", "{wrapped}");
            assert_eq!(title::readable(&content).as_deref(), Some("Fix it"));
            assert!(content.ends_with("</t3_code_context>"));
            // A second pass changes nothing.
            assert_eq!(marked("user", &content).1, content);
        }
        let (_, content) = marked("user", &format!("{handoff}\n\nUser message:\nFix it"));
        assert!(content.contains("Revert it"), "the history is kept");
    }

    #[test]
    fn old_messages_are_not_turns_and_other_text_stays() {
        let old = "[Historical assistant; message; thread=t; run=r; item=i]\nDone";
        for (role, text) in [
            ("assistant", old),
            ("user", old),
            ("user", "Context handoff (fork):\nSelected 1 item."),
        ] {
            let (role, content) = marked(role, text);
            assert_eq!(role, "developer");
            assert!(content.contains(text));
        }
        for text in [
            "Fix it",
            "<user_request>\nFix it\n</user_request>",
            "[Historical note] keep",
            "Note: the T3 server restarted, and I saw this",
            "Why this?\n\nUser message:\nhello",
        ] {
            assert_eq!(marked("user", text), ("user".to_string(), text.to_string()));
        }
        let quote = "Context handoff (x):\nthis is how it starts";
        assert_eq!(marked("assistant", quote).0, "assistant");
    }
}
