use super::*;
use rusqlite::{params, Connection};
use serde_json::Value;

const FIXTURE: &str = include_str!("../../tests/fixtures/project_memory/synthetic_sessions.json");

fn fixture() -> Value {
    serde_json::from_str(FIXTURE).expect("parse synthetic fixture")
}

fn db() -> Connection {
    let conn = crate::adapters::test_support::memory_db();
    ensure_project_memory_tables(&conn).expect("ensure project memory tables");
    conn
}

fn insert_project(conn: &Connection, name: &str, root: &str) -> i64 {
    conn.execute(
        "INSERT INTO projects (name, root_path, created_at, updated_at)
         VALUES (?1, ?2, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        params![name, root],
    )
    .expect("insert project");
    conn.last_insert_rowid()
}

fn insert_session(conn: &Connection, id: &str, project_id: i64, started_at: &str) {
    conn.execute(
        "INSERT INTO sessions (
            id, source_name, project_id, title, started_at, ended_at, message_count
         ) VALUES (?1, 'claude_code', ?2, ?1, ?3, ?3, 1)",
        params![id, project_id, started_at],
    )
    .expect("insert session");
}

fn insert_event(
    conn: &Connection,
    session_id: &str,
    seq: i64,
    role: &str,
    event_type: &str,
    content: &str,
    tool_name: Option<&str>,
    is_error: bool,
) -> i64 {
    conn.execute(
        "INSERT INTO events (
            session_id, seq, timestamp, role, event_type, content, tool_name, is_error
         ) VALUES (?1, ?2, '2026-02-01T10:00:00Z', ?3, ?4, ?5, ?6, ?7)",
        params![
            session_id,
            seq,
            role,
            event_type,
            content,
            tool_name,
            if is_error { 1 } else { 0 }
        ],
    )
    .expect("insert event");
    conn.last_insert_rowid()
}

fn add_shell_command(
    conn: &Connection,
    session_id: &str,
    start_seq: i64,
    command: &str,
    result: Option<&str>,
    is_error: bool,
) -> i64 {
    let payload = serde_json::json!({ "command": command }).to_string();
    insert_event(
        conn,
        session_id,
        start_seq,
        "assistant",
        "tool_use",
        &payload,
        Some("Bash"),
        false,
    );
    let mut next = start_seq + 1;
    if let Some(result_content) = result {
        insert_event(
            conn,
            session_id,
            next,
            "user",
            "tool_result",
            result_content,
            Some("Bash"),
            is_error,
        );
        next += 1;
    }
    next
}

fn add_user_message(conn: &Connection, session_id: &str, seq: i64, content: &str) {
    insert_event(
        conn, session_id, seq, "user", "message", content, None, false,
    );
}

#[test]
fn compound_windows_build_command_preserves_prerequisite() {
    let fx = fixture();
    let compound = fx["compound_windows_command"].as_str().unwrap();
    let conn = db();
    let pid = insert_project(&conn, "Synthetic", "C:/work/synthetic_repo");
    insert_session(&conn, "s1", pid, "2026-02-01T10:00:00Z");
    add_shell_command(
        &conn,
        "s1",
        1,
        compound,
        Some("test result: ok. 5 passed; 0 failed"),
        false,
    );

    let summary = refresh_project_memory(&conn, pid, None).unwrap();
    assert!(summary.knowledge_created >= 2);

    let records = list_project_memory(&conn, pid, false).unwrap();
    let recipe = records
        .iter()
        .find(|r| r.kind == KnowledgeKind::TestCommand)
        .expect("compound test recipe");
    assert_eq!(recipe.freshness_state, FreshnessState::Confirmed);
    assert!(recipe.display_content.contains("vcvars64.bat"));
    assert!(recipe.display_content.contains("&& cargo test --release"));
    assert!(recipe.normalized_content.contains("vcvars64.bat"));
    assert!(recipe.normalized_content.contains("cargo test --release"));

    let prereq = records
        .iter()
        .find(|r| {
            matches!(
                r.kind,
                KnowledgeKind::EnvironmentRequirement | KnowledgeKind::SetupPrerequisite
            )
        })
        .expect("vcvars prerequisite");
    assert!(prereq
        .display_content
        .to_ascii_lowercase()
        .contains("vcvars64.bat"));
    assert_eq!(prereq.environment_scope, EnvironmentScope::Windows);
    assert_eq!(prereq.freshness_state, FreshnessState::Confirmed);
}

#[test]
fn missing_result_command_remains_unknown() {
    let conn = db();
    let pid = insert_project(&conn, "Synthetic", "C:/work/synthetic_repo");
    insert_session(&conn, "s1", pid, "2026-02-01T10:00:00Z");
    add_shell_command(&conn, "s1", 1, "cargo build --release", None, false);

    refresh_project_memory(&conn, pid, None).unwrap();
    let records = list_project_memory(&conn, pid, true).unwrap();
    assert!(
        !records
            .iter()
            .any(|r| r.display_content.contains("cargo build --release")),
        "missing-result command must not be promoted: {:?}",
        records
    );
    assert!(
        search_project_memory(&conn, Some(pid), "cargo build --release", &[], 10)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn failed_commands_cannot_become_verified() {
    let fx = fixture();
    let linker_error = fx["failure_outputs"]["linker"].as_str().unwrap();
    let conn = db();
    let pid = insert_project(&conn, "Synthetic", "C:/work/synthetic_repo");
    insert_session(&conn, "s1", pid, "2026-02-01T10:00:00Z");
    add_shell_command(
        &conn,
        "s1",
        1,
        "cargo test --release",
        Some(linker_error),
        true,
    );

    refresh_project_memory(&conn, pid, None).unwrap();
    let records = list_project_memory(&conn, pid, true).unwrap();
    assert!(
        !records.iter().any(|r| r.kind == KnowledgeKind::TestCommand
            && r.freshness_state == FreshnessState::Confirmed),
        "failed command must not become a verified recipe"
    );
    let observation = records
        .iter()
        .find(|r| r.display_content.contains("cargo test --release"))
        .expect("failed approach observation");
    assert!(matches!(
        observation.freshness_state,
        FreshnessState::Observed | FreshnessState::Uncertain
    ));
    assert_ne!(observation.freshness_state, FreshnessState::Confirmed);
}

#[test]
fn later_confirmed_corrections_supersede_old_knowledge() {
    let conn = db();
    let pid = insert_project(&conn, "Synthetic", "C:/work/synthetic_repo");
    insert_session(&conn, "s1", pid, "2026-02-01T10:00:00Z");
    add_user_message(&conn, "s1", 1, "Always use npm test for verification");
    insert_session(&conn, "s2", pid, "2026-02-02T10:00:00Z");
    add_user_message(
        &conn,
        "s2",
        1,
        "Do not use npm test; use cargo test instead.",
    );

    refresh_project_memory(&conn, pid, None).unwrap();
    let records = list_project_memory(&conn, pid, true).unwrap();
    let old = records
        .iter()
        .find(|r| {
            r.kind == KnowledgeKind::UserPreference
                && r.display_content
                    .to_ascii_lowercase()
                    .contains("always use npm test")
        })
        .expect("old preference");
    let new = records
        .iter()
        .find(|r| {
            r.kind == KnowledgeKind::UserPreference
                && r.display_content
                    .to_ascii_lowercase()
                    .contains("cargo test instead")
        })
        .expect("new preference");
    assert_eq!(old.freshness_state, FreshnessState::Superseded);
    assert_eq!(
        old.superseded_by.as_deref(),
        Some(new.knowledge_key.as_str())
    );
    assert_ne!(new.freshness_state, FreshnessState::Superseded);
}

#[test]
fn repeated_incremental_scans_do_not_duplicate_knowledge() {
    let conn = db();
    let pid = insert_project(&conn, "Synthetic", "C:/work/synthetic_repo");
    insert_session(&conn, "s1", pid, "2026-02-01T10:00:00Z");
    let next = add_shell_command(
        &conn,
        "s1",
        1,
        "cargo test --release",
        Some("test result: ok"),
        false,
    );
    add_user_message(&conn, "s1", next, "Always use cargo test for verification");

    let first = refresh_project_memory(&conn, pid, None).unwrap();
    assert_eq!(first.sessions_processed, 1);
    let count_after_first: i64 = conn
        .query_row("SELECT COUNT(*) FROM project_memory", [], |r| r.get(0))
        .unwrap();
    let evidence_after_first: i64 = conn
        .query_row("SELECT COUNT(*) FROM project_memory_evidence", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert!(count_after_first >= 2);
    assert!(evidence_after_first >= 2);

    let second = refresh_project_memory(&conn, pid, None).unwrap();
    assert_eq!(second.sessions_processed, 0);
    assert_eq!(second.sessions_skipped, 1);
    let count_after_second: i64 = conn
        .query_row("SELECT COUNT(*) FROM project_memory", [], |r| r.get(0))
        .unwrap();
    let evidence_after_second: i64 = conn
        .query_row("SELECT COUNT(*) FROM project_memory_evidence", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(count_after_first, count_after_second);
    assert_eq!(evidence_after_first, evidence_after_second);
    let records = list_project_memory(&conn, pid, true).unwrap();
    for record in records {
        assert!(record.evidence_count >= 1);
        assert!(record.distinct_session_count >= 1);
    }
}

#[test]
fn user_rejection_survives_rescan() {
    let conn = db();
    let pid = insert_project(&conn, "Synthetic", "C:/work/synthetic_repo");
    insert_session(&conn, "s1", pid, "2026-02-01T10:00:00Z");
    let next = add_shell_command(
        &conn,
        "s1",
        1,
        "cargo test --release",
        Some("test result: ok"),
        false,
    );
    refresh_project_memory(&conn, pid, None).unwrap();
    let records = list_project_memory(&conn, pid, true).unwrap();
    let recipe = records
        .iter()
        .find(|r| r.kind == KnowledgeKind::TestCommand)
        .expect("recipe");
    let rejected = set_memory_confirmation(&conn, recipe.id, UserConfirmationState::Rejected)
        .unwrap()
        .expect("updated record");
    assert_eq!(rejected.freshness_state, FreshnessState::Rejected);
    assert_eq!(
        rejected.user_confirmation_state,
        UserConfirmationState::Rejected
    );

    // Force a changed-session rescan as well as an unchanged rescan.
    refresh_project_memory(&conn, pid, None).unwrap();
    add_shell_command(
        &conn,
        "s1",
        next,
        "cargo test --release",
        Some("test result: ok"),
        false,
    );
    refresh_project_memory(&conn, pid, None).unwrap();

    let after = list_project_memory(&conn, pid, true).unwrap();
    let still_rejected = after
        .iter()
        .find(|r| r.id == recipe.id)
        .expect("rejected record remains");
    assert_eq!(still_rejected.freshness_state, FreshnessState::Rejected);
    assert_eq!(
        still_rejected.user_confirmation_state,
        UserConfirmationState::Rejected
    );
    let found = search_project_memory(&conn, Some(pid), "cargo test --release", &[], 10).unwrap();
    assert!(found.iter().all(|r| r.id != recipe.id));
}

#[test]
fn cross_project_leakage_is_prevented() {
    let conn = db();
    let pid_a = insert_project(&conn, "Project A", "C:/work/project_a");
    let pid_b = insert_project(&conn, "Project B", "C:/work/project_b");
    insert_session(&conn, "sa", pid_a, "2026-02-01T10:00:00Z");
    add_shell_command(
        &conn,
        "sa",
        1,
        "cargo test --workspace",
        Some("test result: ok"),
        false,
    );
    insert_session(&conn, "sb", pid_b, "2026-02-01T10:00:00Z");
    let next = add_shell_command(
        &conn,
        "sb",
        1,
        "cargo test --workspace",
        Some("test result: ok"),
        false,
    );
    add_user_message(&conn, "sb", next, "Always use pnpm for builds");

    refresh_project_memory(&conn, pid_a, None).unwrap();
    let a_records = list_project_memory(&conn, pid_a, true).unwrap();
    assert!(!a_records.is_empty());
    assert!(a_records.iter().all(|r| r.canonical_project_id == pid_a));
    assert!(!a_records.iter().any(|r| r.display_content.contains("pnpm")));
    assert!(search_project_memory(&conn, Some(pid_a), "pnpm", &[], 10)
        .unwrap()
        .is_empty());

    refresh_project_memory(&conn, pid_b, None).unwrap();
    let b_records = list_project_memory(&conn, pid_b, true).unwrap();
    assert!(b_records.iter().all(|r| r.canonical_project_id == pid_b));
    assert!(b_records.iter().any(|r| r.display_content.contains("pnpm")));
    assert!(search_project_memory(&conn, Some(pid_b), "pnpm", &[], 10)
        .unwrap()
        .iter()
        .any(|r| r.display_content.contains("pnpm")));
    assert!(search_project_memory(&conn, Some(pid_a), "pnpm", &[], 10)
        .unwrap()
        .is_empty());

    let a_recipe = a_records
        .iter()
        .find(|r| r.kind == KnowledgeKind::TestCommand)
        .unwrap();
    let b_recipe = b_records
        .iter()
        .find(|r| r.kind == KnowledgeKind::TestCommand)
        .unwrap();
    assert_ne!(a_recipe.id, b_recipe.id);
    let total: i64 = conn
        .query_row("SELECT COUNT(*) FROM project_memory", [], |r| r.get(0))
        .unwrap();
    assert_eq!(total, 3);
}

#[test]
fn machine_local_paths_stay_out_of_shared_instructions() {
    let fx = fixture();
    let compound = fx["compound_windows_command"].as_str().unwrap();
    let conn = db();
    let pid = insert_project(&conn, "Synthetic", "C:/work/synthetic_repo");
    insert_session(&conn, "s1", pid, "2026-02-01T10:00:00Z");
    add_shell_command(
        &conn,
        "s1",
        1,
        compound,
        Some("test result: ok. 5 passed"),
        false,
    );
    refresh_project_memory(&conn, pid, None).unwrap();

    let block = propose_project_instructions(&conn, pid, None).unwrap();
    assert!(!block.persistent_project_markdown.contains("C:\\Users"));
    assert!(!block
        .persistent_project_markdown
        .contains("C:\\Program Files"));
    assert!(!block.persistent_project_markdown.contains("vcvars64.bat"));
    assert!(!block.persistent_project_markdown.contains(":\\"));
    assert!(block
        .persistent_project_markdown
        .contains("cargo test --release"));
    assert!(block.machine_local_prerequisites.contains("vcvars64.bat"));
    assert!(block
        .machine_local_prerequisites
        .contains("C:\\Program Files"));
    assert!(!block.evidence_refs.is_empty());
}

#[test]
fn stale_file_detection_marks_missing_referenced_file() {
    let base = std::env::temp_dir().join(format!(
        "palinex_project_memory_stale_{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let manifest = base.join("Cargo.toml");
    std::fs::write(&manifest, "[package]\nname = \"synthetic\"\n").unwrap();
    let root_string = base.to_string_lossy().to_string();

    let conn = db();
    let pid = insert_project(&conn, "Synthetic", &root_string);
    insert_session(&conn, "s1", pid, "2026-02-01T10:00:00Z");
    add_shell_command(
        &conn,
        "s1",
        1,
        "cargo test --manifest-path Cargo.toml",
        Some("test result: ok"),
        false,
    );

    refresh_project_memory(&conn, pid, Some(&base)).unwrap();
    let records = list_project_memory(&conn, pid, true).unwrap();
    let recipe = records
        .iter()
        .find(|r| r.kind == KnowledgeKind::TestCommand)
        .expect("recipe");
    assert!(recipe.relevant_paths.iter().any(|p| p == "Cargo.toml"));
    assert_eq!(recipe.freshness_state, FreshnessState::Confirmed);

    std::fs::remove_file(&manifest).unwrap();
    let second = refresh_project_memory(&conn, pid, Some(&base)).unwrap();
    assert_eq!(second.sessions_skipped, 1);
    let after = list_project_memory(&conn, pid, true).unwrap();
    let stale = after
        .iter()
        .find(|r| r.id == recipe.id)
        .expect("recipe remains");
    assert_eq!(stale.freshness_state, FreshnessState::Stale);
    let _ = std::fs::remove_dir_all(&base);
}

#[test]
fn synthetic_secrets_are_redacted_from_memory_and_evidence() {
    let fx = fixture();
    let secret = fx["synthetic_secret"].as_str().unwrap();
    let env_secret = fx["synthetic_env_secret"].as_str().unwrap();
    let conn = db();
    let pid = insert_project(&conn, "Synthetic", "C:/work/synthetic_repo");
    insert_session(&conn, "s1", pid, "2026-02-01T10:00:00Z");
    add_user_message(
        &conn,
        "s1",
        1,
        &format!("Always use token {} for API calls", secret),
    );
    add_shell_command(
        &conn,
        "s1",
        2,
        &format!("export API_KEY={} && cargo test", env_secret),
        Some("test result: ok"),
        false,
    );

    refresh_project_memory(&conn, pid, None).unwrap();
    let records = list_project_memory(&conn, pid, true).unwrap();
    assert!(!records.is_empty());
    for record in &records {
        assert!(!record.display_content.contains(secret));
        assert!(!record.normalized_content.contains(secret));
        assert!(!record.display_content.contains(env_secret));
        assert!(!record.normalized_content.contains(env_secret));
    }
    let mut stmt = conn
        .prepare("SELECT snippet FROM project_memory_evidence")
        .unwrap();
    let snippets: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(!snippets.is_empty());
    for snippet in snippets {
        assert!(!snippet.contains(secret));
        assert!(!snippet.contains(env_secret));
    }
    let block = propose_project_instructions(&conn, pid, None).unwrap();
    assert!(!block.persistent_project_markdown.contains(secret));
    assert!(!block.persistent_project_markdown.contains(env_secret));
}

#[test]
fn troubleshooting_links_only_compatible_recovery() {
    let fx = fixture();
    let module_error = fx["failure_outputs"]["module"].as_str().unwrap();
    let conn = db();
    let pid = insert_project(&conn, "Synthetic", "C:/work/synthetic_repo");
    insert_session(&conn, "s1", pid, "2026-02-01T10:00:00Z");
    let next = add_shell_command(&conn, "s1", 1, "python -m pytest", Some(module_error), true);
    let next = add_shell_command(&conn, "s1", next, "git status", Some("clean"), false);
    add_shell_command(
        &conn,
        "s1",
        next,
        "pip install synthetic_pkg",
        Some("Successfully installed synthetic_pkg"),
        false,
    );

    refresh_project_memory(&conn, pid, None).unwrap();
    let resolutions =
        get_troubleshooting_resolutions(&conn, Some(pid), "ModuleNotFoundError", 10).unwrap();
    assert_eq!(resolutions.len(), 1);
    let resolution = &resolutions[0];
    assert_eq!(resolution.kind, KnowledgeKind::TroubleshootingResolution);
    assert_eq!(resolution.freshness_state, FreshnessState::Confirmed);
    assert!(resolution
        .display_content
        .contains("pip install synthetic_pkg"));
    assert!(!resolution.display_content.contains("git status"));
    assert!(resolution.evidence_count >= 2);

    let all = list_project_memory(&conn, pid, true).unwrap();
    assert!(all.iter().any(|r| {
        r.kind == KnowledgeKind::TroubleshootingResolution
            && r.normalized_content.starts_with("failed_approach:")
            && matches!(
                r.freshness_state,
                FreshnessState::Observed | FreshnessState::Uncertain
            )
    }));
}

#[test]
fn repeated_failures_downgrade_previously_confirmed_recipe() {
    let conn = db();
    let pid = insert_project(&conn, "Synthetic", "C:/work/synthetic_repo");
    insert_session(&conn, "s1", pid, "2026-02-01T10:00:00Z");
    add_shell_command(
        &conn,
        "s1",
        1,
        "cargo test --release",
        Some("test result: ok"),
        false,
    );
    insert_session(&conn, "s2", pid, "2026-02-02T10:00:00Z");
    add_shell_command(
        &conn,
        "s2",
        1,
        "cargo test --release",
        Some("error: test failed"),
        true,
    );
    insert_session(&conn, "s3", pid, "2026-02-03T10:00:00Z");
    add_shell_command(
        &conn,
        "s3",
        1,
        "cargo test --release",
        Some("error: test failed"),
        true,
    );

    refresh_project_memory(&conn, pid, None).unwrap();
    let records = list_project_memory(&conn, pid, true).unwrap();
    let recipe = records
        .iter()
        .find(|r| r.kind == KnowledgeKind::TestCommand)
        .expect("recipe");
    assert!(matches!(
        recipe.freshness_state,
        FreshnessState::Stale | FreshnessState::Uncertain
    ));
    assert_ne!(recipe.freshness_state, FreshnessState::Confirmed);
}

#[test]
fn refreshes_at_the_same_time_do_not_fail() {
    for round in 0..5 {
        let dir = std::env::temp_dir().join(format!(
            "palinex-memory-race-{}-{round}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let database = crate::database::Database::open(&dir.join("race.db")).unwrap();
        let pid = {
            let conn = database.conn.lock().unwrap();
            let pid = insert_project(&conn, "race", "/tmp/race");
            for n in 0..20 {
                let id = format!("s{n}");
                insert_session(&conn, &id, pid, "2026-02-01T10:00:00Z");
                let command = format!("cargo test case_{n}");
                add_shell_command(&conn, &id, 1, &command, Some("test result: ok"), false);
            }
            pid
        };
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let conn = database.concurrent_rw_conn().unwrap();
                    start.wait();
                    refresh_project_memory(&conn, pid, None).unwrap();
                });
            }
        });
        drop(database);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
