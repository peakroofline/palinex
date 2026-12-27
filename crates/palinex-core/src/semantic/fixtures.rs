//! Synthetic fixtures for semantic pipeline tests. All content is fabricated;
//! no real user data is used.

use anyhow::Result;
use rusqlite::{params, Connection};

pub const INITIAL_MIGRATION: &str = include_str!("../../migrations/001_initial.sql");
pub const ANALYTICS_MIGRATION: &str = include_str!("../../migrations/002_analytics.sql");
pub const ANALYTICS_INDEX_MIGRATION: &str =
    include_str!("../../migrations/003_analytics_indexes.sql");
pub const TELEMETRY_MIGRATION: &str = include_str!("../../migrations/004_telemetry_integrity.sql");
pub const SEMANTIC_MIGRATION: &str = include_str!("../../migrations/005_semantic_intelligence.sql");

pub fn apply_all_migrations(conn: &Connection) -> Result<()> {
    conn.execute_batch(INITIAL_MIGRATION)?;
    conn.execute_batch(ANALYTICS_MIGRATION)?;
    conn.execute_batch(ANALYTICS_INDEX_MIGRATION)?;
    conn.execute_batch(TELEMETRY_MIGRATION)?;
    conn.execute_batch(SEMANTIC_MIGRATION)?;
    // Columns normally added by Database::open/ensure_column in earlier migrations.
    let cols: Vec<String> = conn
        .prepare("PRAGMA table_info(sessions)")?
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !cols.iter().any(|c| c == "project_provenance") {
        conn.execute_batch("ALTER TABLE sessions ADD COLUMN project_provenance TEXT;")?;
    }
    if !cols.iter().any(|c| c == "project_confidence") {
        conn.execute_batch(
            "ALTER TABLE sessions ADD COLUMN project_confidence REAL NOT NULL DEFAULT 0.0;",
        )?;
    }
    Ok(())
}

pub fn synthetic_db() -> Connection {
    let conn = Connection::open_in_memory().expect("open synthetic memory db");
    apply_all_migrations(&conn).expect("apply migrations");
    seed(&conn).expect("seed synthetic fixtures");
    conn
}

#[allow(clippy::too_many_arguments)]
fn insert_session(
    conn: &Connection,
    id: &str,
    source: &str,
    project_id: Option<i64>,
    title: &str,
    started_at: &str,
    model: &str,
    estimated_cost: f64,
) -> Result<()> {
    conn.execute(
        "INSERT INTO sessions (id, source_name, project_id, title, cwd, primary_model, started_at,
            ended_at, message_count, user_turns, assistant_turns, tool_call_count, input_tokens,
            output_tokens, cache_read_tokens, cache_write_tokens, estimated_cost_usd,
            correction_signals, error_signals)
         VALUES (?1,?2,?3,?4,?5,?6,?7,?7,0,0,0,0,0,0,0,0,?8,0,0)",
        params![
            id,
            source,
            project_id,
            title,
            "C:\\synthetic\\project-a",
            model,
            started_at,
            estimated_cost
        ],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn insert_event(
    conn: &Connection,
    id: i64,
    session_id: &str,
    seq: i64,
    ts: &str,
    role: &str,
    event_type: &str,
    content: &str,
    tool_name: Option<&str>,
    is_error: bool,
) -> Result<()> {
    conn.execute(
        "INSERT INTO events (id, session_id, seq, timestamp, role, event_type, model, content,
            tool_name, is_error, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens)
         VALUES (?1,?2,?3,?4,?5,?6,'synthetic-model',?7,?8,?9,0,0,0,0)",
        params![
            id,
            session_id,
            seq,
            ts,
            role,
            event_type,
            content,
            tool_name,
            if is_error { 1 } else { 0 }
        ],
    )?;
    Ok(())
}

fn seed(conn: &Connection) -> Result<()> {
    conn.execute(
        "INSERT INTO sources (id, name, root_path, detected, last_scanned_at)
         VALUES (1,'claude_code','C:\\synthetic\\claude',1,'2026-07-10T00:00:00Z'),
                (2,'gemini_cli','C:\\synthetic\\gemini',1,'2026-07-10T00:00:00Z')",
        [],
    )?;
    conn.execute(
        "INSERT INTO projects (id, name, root_path, git_remote, primary_language, manifests_json,
            has_agents_md, has_claude_md, created_at, updated_at)
         VALUES (1,'SyntheticProjectA','C:\\synthetic\\project-a','git@example.invalid:org/synthetic.git','Python','[]',0,0,'2026-01-01','2026-01-01')",
        [],
    )?;

    // 1. Multiple objectives in one session.
    insert_session(
        conn,
        "sess_multi",
        "claude_code",
        Some(1),
        "Multi objective",
        "2026-07-01T10:00:00Z",
        "synthetic-model",
        1.0,
    )?;
    insert_event(
        conn,
        1,
        "sess_multi",
        1,
        "2026-07-01T10:00:00Z",
        "user",
        "message",
        "Implement a parser for CSV files.",
        None,
        false,
    )?;
    insert_event(
        conn,
        2,
        "sess_multi",
        2,
        "2026-07-01T10:01:00Z",
        "assistant",
        "message",
        "I will inspect the repository.",
        None,
        false,
    )?;
    insert_event(
        conn,
        3,
        "sess_multi",
        3,
        "2026-07-01T10:02:00Z",
        "assistant",
        "tool_use",
        r#"{"file_path":"src/parser.py"}"#,
        Some("Read"),
        false,
    )?;
    insert_event(
        conn,
        4,
        "sess_multi",
        4,
        "2026-07-01T10:03:00Z",
        "user",
        "tool_result",
        "file contents",
        None,
        false,
    )?;
    insert_event(
        conn,
        5,
        "sess_multi",
        5,
        "2026-07-01T10:04:00Z",
        "assistant",
        "message",
        "Implemented the parser.",
        None,
        false,
    )?;
    insert_event(
        conn,
        6,
        "sess_multi",
        6,
        "2026-07-01T12:00:00Z",
        "user",
        "message",
        "Now build a separate CLI command to export JSON.",
        None,
        false,
    )?;
    insert_event(
        conn,
        7,
        "sess_multi",
        7,
        "2026-07-01T12:01:00Z",
        "assistant",
        "message",
        "I will create the CLI.",
        None,
        false,
    )?;
    insert_event(
        conn,
        8,
        "sess_multi",
        8,
        "2026-07-01T12:02:00Z",
        "assistant",
        "tool_use",
        r#"{"file_path":"src/cli.py"}"#,
        Some("Write"),
        false,
    )?;
    insert_event(
        conn,
        9,
        "sess_multi",
        9,
        "2026-07-01T12:03:00Z",
        "user",
        "tool_result",
        "written",
        None,
        false,
    )?;
    insert_event(
        conn,
        10,
        "sess_multi",
        10,
        "2026-07-01T12:04:00Z",
        "assistant",
        "message",
        "CLI done.",
        None,
        false,
    )?;

    // 2. Interrupted session, failed test followed by passing test.
    insert_session(
        conn,
        "sess_interrupted",
        "claude_code",
        Some(1),
        "Interrupted parser fix",
        "2026-07-02T10:00:00Z",
        "synthetic-model",
        0.5,
    )?;
    insert_event(
        conn,
        11,
        "sess_interrupted",
        1,
        "2026-07-02T10:00:00Z",
        "user",
        "message",
        "Fix the parser crash on empty input.",
        None,
        false,
    )?;
    insert_event(
        conn,
        12,
        "sess_interrupted",
        2,
        "2026-07-02T10:01:00Z",
        "assistant",
        "message",
        "Investigating the crash.",
        None,
        false,
    )?;
    insert_event(
        conn,
        13,
        "sess_interrupted",
        3,
        "2026-07-02T10:02:00Z",
        "user",
        "message",
        "[request interrupted by user]",
        None,
        false,
    )?;
    insert_event(
        conn,
        14,
        "sess_interrupted",
        4,
        "2026-07-02T10:03:00Z",
        "user",
        "message",
        "continue",
        None,
        false,
    )?;
    insert_event(
        conn,
        15,
        "sess_interrupted",
        5,
        "2026-07-02T10:04:00Z",
        "assistant",
        "tool_use",
        r#"{"command":"pytest tests/test_parser.py"}"#,
        Some("Bash"),
        false,
    )?;
    insert_event(
        conn,
        16,
        "sess_interrupted",
        6,
        "2026-07-02T10:05:00Z",
        "tool",
        "tool_result",
        "Exit code 1\nFAILED tests/test_parser.py::test_empty",
        None,
        true,
    )?;
    insert_event(
        conn,
        17,
        "sess_interrupted",
        7,
        "2026-07-02T10:06:00Z",
        "assistant",
        "message",
        "I will fix the guard.",
        None,
        false,
    )?;
    insert_event(
        conn,
        18,
        "sess_interrupted",
        8,
        "2026-07-02T10:07:00Z",
        "assistant",
        "tool_use",
        r#"{"file_path":"src/parser.py"}"#,
        Some("Edit"),
        false,
    )?;
    insert_event(
        conn,
        19,
        "sess_interrupted",
        9,
        "2026-07-02T10:08:00Z",
        "user",
        "tool_result",
        "updated",
        None,
        false,
    )?;
    insert_event(
        conn,
        20,
        "sess_interrupted",
        10,
        "2026-07-02T10:09:00Z",
        "assistant",
        "tool_use",
        r#"{"command":"pytest tests/test_parser.py"}"#,
        Some("Bash"),
        false,
    )?;
    insert_event(
        conn,
        21,
        "sess_interrupted",
        11,
        "2026-07-02T10:10:00Z",
        "tool",
        "tool_result",
        "1 passed",
        None,
        false,
    )?;
    insert_event(
        conn,
        22,
        "sess_interrupted",
        12,
        "2026-07-02T10:11:00Z",
        "assistant",
        "message",
        "Fixed; tests pass.",
        None,
        false,
    )?;

    // 3. Correction followed by resolution.
    insert_session(
        conn,
        "sess_correction",
        "claude_code",
        Some(1),
        "Correction",
        "2026-07-03T10:00:00Z",
        "synthetic-model",
        0.25,
    )?;
    insert_event(
        conn,
        23,
        "sess_correction",
        1,
        "2026-07-03T10:00:00Z",
        "user",
        "message",
        "Fix the login redirect bug.",
        None,
        false,
    )?;
    insert_event(
        conn,
        24,
        "sess_correction",
        2,
        "2026-07-03T10:01:00Z",
        "assistant",
        "message",
        "Done, fixed the redirect.",
        None,
        false,
    )?;
    insert_event(
        conn,
        25,
        "sess_correction",
        3,
        "2026-07-03T10:02:00Z",
        "user",
        "message",
        "No, that's wrong; still failing.",
        None,
        false,
    )?;
    insert_event(
        conn,
        26,
        "sess_correction",
        4,
        "2026-07-03T10:03:00Z",
        "assistant",
        "tool_use",
        r#"{"file_path":"src/auth.py"}"#,
        Some("Edit"),
        false,
    )?;
    insert_event(
        conn,
        27,
        "sess_correction",
        5,
        "2026-07-03T10:04:00Z",
        "user",
        "tool_result",
        "updated",
        None,
        false,
    )?;
    insert_event(
        conn,
        28,
        "sess_correction",
        6,
        "2026-07-03T10:05:00Z",
        "assistant",
        "message",
        "Fixed the redirect and verified manually.",
        None,
        false,
    )?;

    // 4. Changed requirement within one task.
    insert_session(
        conn,
        "sess_requirement",
        "claude_code",
        Some(1),
        "Requirement change",
        "2026-07-04T10:00:00Z",
        "synthetic-model",
        0.2,
    )?;
    insert_event(
        conn,
        29,
        "sess_requirement",
        1,
        "2026-07-04T10:00:00Z",
        "user",
        "message",
        "Add a configuration loader for the service.",
        None,
        false,
    )?;
    insert_event(
        conn,
        30,
        "sess_requirement",
        2,
        "2026-07-04T10:01:00Z",
        "assistant",
        "message",
        "Implemented a YAML loader.",
        None,
        false,
    )?;
    insert_event(
        conn,
        31,
        "sess_requirement",
        3,
        "2026-07-04T10:02:00Z",
        "user",
        "message",
        "Actually change it to use JSON instead of YAML.",
        None,
        false,
    )?;
    insert_event(
        conn,
        32,
        "sess_requirement",
        4,
        "2026-07-04T10:03:00Z",
        "assistant",
        "message",
        "Switched the loader to JSON.",
        None,
        false,
    )?;

    // 5. System continuation summary only (no candidate human request).
    insert_session(
        conn,
        "sess_continuation",
        "claude_code",
        Some(1),
        "Continuation",
        "2026-07-05T10:00:00Z",
        "synthetic-model",
        0.0,
    )?;
    insert_event(conn, 33, "sess_continuation", 1, "2026-07-05T10:00:00Z", "user", "message", "This session is being continued from a previous conversation that ran out of context. Summary: previous work.", None, false)?;
    insert_event(
        conn,
        34,
        "sess_continuation",
        2,
        "2026-07-05T10:01:00Z",
        "assistant",
        "message",
        "Continuing previous work.",
        None,
        false,
    )?;

    // 6. Duplicate user records.
    insert_session(
        conn,
        "sess_duplicate",
        "gemini_cli",
        Some(1),
        "Duplicate",
        "2026-07-06T10:00:00Z",
        "synthetic-model",
        0.0,
    )?;
    insert_event(
        conn,
        35,
        "sess_duplicate",
        1,
        "2026-07-06T10:00:00Z",
        "user",
        "message",
        "Create a backup script for the data folder.",
        None,
        false,
    )?;
    insert_event(
        conn,
        36,
        "sess_duplicate",
        2,
        "2026-07-06T10:00:01Z",
        "assistant",
        "message",
        "Okay.",
        None,
        false,
    )?;
    insert_event(
        conn,
        37,
        "sess_duplicate",
        3,
        "2026-07-06T10:00:02Z",
        "user",
        "message",
        "Create a backup script for the data folder.",
        None,
        false,
    )?;
    insert_event(
        conn,
        38,
        "sess_duplicate",
        4,
        "2026-07-06T10:00:03Z",
        "assistant",
        "message",
        "Done.",
        None,
        false,
    )?;

    // 7. Apparent completion claim without tests.
    insert_session(
        conn,
        "sess_claim",
        "claude_code",
        Some(1),
        "Claim",
        "2026-07-07T10:00:00Z",
        "synthetic-model",
        0.1,
    )?;
    insert_event(
        conn,
        39,
        "sess_claim",
        1,
        "2026-07-07T10:00:00Z",
        "user",
        "message",
        "Optimize the report exporter.",
        None,
        false,
    )?;
    insert_event(
        conn,
        40,
        "sess_claim",
        2,
        "2026-07-07T10:01:00Z",
        "assistant",
        "message",
        "Done, everything is complete and successful.",
        None,
        false,
    )?;

    // 8. Failed test followed by passing test (separate fixture from interruption).
    insert_session(
        conn,
        "sess_failed_pass",
        "claude_code",
        Some(1),
        "Failed pass",
        "2026-07-08T10:00:00Z",
        "synthetic-model",
        0.3,
    )?;
    insert_event(
        conn,
        41,
        "sess_failed_pass",
        1,
        "2026-07-08T10:00:00Z",
        "user",
        "message",
        "Fix failing math tests.",
        None,
        false,
    )?;
    insert_event(
        conn,
        42,
        "sess_failed_pass",
        2,
        "2026-07-08T10:01:00Z",
        "assistant",
        "tool_use",
        r#"{"command":"pytest tests/test_math.py"}"#,
        Some("Bash"),
        false,
    )?;
    insert_event(
        conn,
        43,
        "sess_failed_pass",
        3,
        "2026-07-08T10:02:00Z",
        "tool",
        "tool_result",
        "Exit code 1\nFAILED tests/test_math.py::test_add",
        None,
        true,
    )?;
    insert_event(
        conn,
        44,
        "sess_failed_pass",
        4,
        "2026-07-08T10:03:00Z",
        "assistant",
        "tool_use",
        r#"{"file_path":"src/math.py"}"#,
        Some("Edit"),
        false,
    )?;
    insert_event(
        conn,
        45,
        "sess_failed_pass",
        5,
        "2026-07-08T10:04:00Z",
        "user",
        "tool_result",
        "updated",
        None,
        false,
    )?;
    insert_event(
        conn,
        46,
        "sess_failed_pass",
        6,
        "2026-07-08T10:05:00Z",
        "assistant",
        "tool_use",
        r#"{"command":"pytest tests/test_math.py"}"#,
        Some("Bash"),
        false,
    )?;
    insert_event(
        conn,
        47,
        "sess_failed_pass",
        7,
        "2026-07-08T10:06:00Z",
        "tool",
        "tool_result",
        "1 passed",
        None,
        false,
    )?;
    insert_event(
        conn,
        48,
        "sess_failed_pass",
        8,
        "2026-07-08T10:07:00Z",
        "assistant",
        "message",
        "Fixed and tests pass.",
        None,
        false,
    )?;

    // 9. Missing repository information (unlinked session).
    insert_session(
        conn,
        "sess_norepo",
        "gemini_cli",
        None,
        "No repo",
        "2026-07-09T10:00:00Z",
        "synthetic-model",
        0.0,
    )?;
    insert_event(
        conn,
        49,
        "sess_norepo",
        1,
        "2026-07-09T10:00:00Z",
        "user",
        "message",
        "Explain how the cache module works.",
        None,
        false,
    )?;
    insert_event(
        conn,
        50,
        "sess_norepo",
        2,
        "2026-07-09T10:01:00Z",
        "assistant",
        "message",
        "The cache module stores entries in memory.",
        None,
        false,
    )?;

    // 10. Sensitive content (fabricated credentials/emails/paths/private URL).
    insert_session(
        conn,
        "sess_sensitive",
        "claude_code",
        Some(1),
        "Sensitive",
        "2026-07-10T10:00:00Z",
        "synthetic-model",
        0.1,
    )?;
    insert_event(conn, 51, "sess_sensitive", 1, "2026-07-10T10:00:00Z", "user", "message", "Use API_KEY=sk-synthetic1234567890abcdef with admin@example.com and path C:\\Users\\Alice\\secret\\config.json and url https://localhost:9443/admin?token=abc to deploy.", None, false)?;
    insert_event(
        conn,
        52,
        "sess_sensitive",
        2,
        "2026-07-10T10:01:00Z",
        "assistant",
        "message",
        "I will update the configuration.",
        None,
        false,
    )?;

    // 11-12. Cross-task repeated objective/failure evidence.
    insert_session(
        conn,
        "sess_cross_1",
        "claude_code",
        Some(1),
        "Cross 1",
        "2026-07-11T10:00:00Z",
        "synthetic-model",
        0.4,
    )?;
    insert_event(
        conn,
        53,
        "sess_cross_1",
        1,
        "2026-07-11T10:00:00Z",
        "user",
        "message",
        "Fix failing parser tests and handle empty input.",
        None,
        false,
    )?;
    insert_event(
        conn,
        54,
        "sess_cross_1",
        2,
        "2026-07-11T10:01:00Z",
        "assistant",
        "tool_use",
        r#"{"command":"pytest tests/test_parser.py"}"#,
        Some("Bash"),
        false,
    )?;
    insert_event(
        conn,
        55,
        "sess_cross_1",
        3,
        "2026-07-11T10:02:00Z",
        "tool",
        "tool_result",
        "Exit code 1\nFAILED tests/test_parser.py::test_empty",
        None,
        true,
    )?;
    insert_event(
        conn,
        56,
        "sess_cross_1",
        4,
        "2026-07-11T10:03:00Z",
        "assistant",
        "message",
        "I will fix the parser test failure.",
        None,
        false,
    )?;
    insert_session(
        conn,
        "sess_cross_2",
        "claude_code",
        Some(1),
        "Cross 2",
        "2026-07-11T11:00:00Z",
        "synthetic-model",
        0.4,
    )?;
    insert_event(
        conn,
        57,
        "sess_cross_2",
        1,
        "2026-07-11T11:00:00Z",
        "user",
        "message",
        "Fix failing parser tests and handle empty input.",
        None,
        false,
    )?;
    insert_event(
        conn,
        58,
        "sess_cross_2",
        2,
        "2026-07-11T11:01:00Z",
        "assistant",
        "tool_use",
        r#"{"command":"pytest tests/test_parser.py"}"#,
        Some("Bash"),
        false,
    )?;
    insert_event(
        conn,
        59,
        "sess_cross_2",
        3,
        "2026-07-11T11:02:00Z",
        "tool",
        "tool_result",
        "Exit code 1\nFAILED tests/test_parser.py::test_empty",
        None,
        true,
    )?;
    insert_event(
        conn,
        60,
        "sess_cross_2",
        4,
        "2026-07-11T11:03:00Z",
        "assistant",
        "message",
        "Fixed the parser test failure.",
        None,
        false,
    )?;

    Ok(())
}
