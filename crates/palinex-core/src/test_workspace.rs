//! Synthetic data for tests. It is not in release builds.
//!
//! `palinex seed-test-data` fills an empty database with:
//! - 3 projects and 42 sessions of 6 agents over the last 120 days, with
//!   repeated file reads, repeated tool errors and test fixes
//! - 1 draft `AGENTS.md` and 3 benchmarks with 11 checked tasks
//! - 2 finished tests of 3 models, and 1 test with and without context
//! - 2 environments, and commits for Trends

use anyhow::{anyhow, Context, Result};
use chrono::{Duration, NaiveDate, Utc};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use serde_json::json;

use crate::adapters::ParsedEvent;
use crate::benchmarks::templates::{
    instantiate_template, template_ids, template_spec, verify_template_instance, SeededRng,
};
use crate::benchmarks::verifiers::{validate_task_parts, verify};
use crate::environments::discovery::CandidateSpec;
use crate::environments::{
    ChecklistItem, ChecklistStatus, ReadinessSummary, ORIGIN_DERIVED, ORIGIN_RECONSTRUCTED,
    REQUIRED_RECONSTRUCTION_ITEMS,
};
use crate::optimizer::apply::unified_diff;
use crate::optimizer::context::select_project_evidence;
use crate::optimizer::{
    empty_redaction_report, estimate_tokens, resolve_project, ArtifactEvidenceDocument,
    EvidenceBundle, GenerationInfo, OPTIMIZER_PROMPT_VERSION, OPTIMIZER_SCHEMA_VERSION,
};
use crate::pricing;
use crate::provenance::write_session_provenance;

const TEST_BASE_COMMIT: &str = "a1b2c3d4e5f6a1b2c3d4e5f6a1b2c3d4e5f6a1b2";

const MODELS_ARENA: [&str; 3] = [
    "accounts/fireworks/models/deepseek-v3p1",
    "accounts/fireworks/models/qwen3-coder-480b-a35b-instruct",
    "accounts/fireworks/models/llama-v3p3-70b-instruct",
];

#[derive(Clone, Copy)]
enum ProjectKind {
    AcmeApi,
    PyBilling,
    WebConsole,
}

#[derive(Clone, Copy)]
enum SessionScenario {
    ReadAndEditError,
    FailToPassTest,
    HumanCorrection,
    StandardWork,
}

struct SessionSpec {
    id: &'static str,
    source_name: &'static str,
    project: ProjectKind,
    title: &'static str,
    model: &'static str,
    days_ago: i64,
    hour: u32,
    tool_call_count: i64,
    scenario: SessionScenario,
    input_tokens: i64,
    output_tokens: i64,
    cache_read_tokens: i64,
    cache_write_tokens: i64,
}

struct TaskSeed {
    title: &'static str,
    category: &'static str,
    difficulty: &'static str,
    origin: &'static str,
    source_session_id: Option<&'static str>,
    prompt: &'static str,
    starter_code: Option<&'static str>,
    constraints: Vec<&'static str>,
    verification_type: &'static str,
    verification_spec_json: &'static str,
    reference_solution: &'static str,
}

fn ensure_column(conn: &Connection, table: &str, column: &str, ddl: &str) -> Result<()> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info(\"{}\")", table))?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if !cols.iter().any(|c| c == column) {
        conn.execute_batch(&format!(
            "ALTER TABLE \"{}\" ADD COLUMN \"{}\" {}",
            table, column, ddl
        ))
        .with_context(|| format!("failed to add column {table}.{column}"))?;
    }
    Ok(())
}

fn ensure_runtime_columns(conn: &Connection) -> Result<()> {
    ensure_column(conn, "sessions", "project_provenance", "TEXT")?;
    ensure_column(
        conn,
        "sessions",
        "project_confidence",
        "REAL NOT NULL DEFAULT 0.0",
    )?;
    ensure_column(conn, "model_usage", "pricing_source", "TEXT")?;
    ensure_column(conn, "model_usage", "pricing_version", "TEXT")?;
    ensure_column(conn, "model_usage", "pricing_status", "TEXT")?;
    ensure_column(
        conn,
        "model_usage",
        "pricing_coverage",
        "REAL NOT NULL DEFAULT 1.0",
    )?;
    Ok(())
}

fn ts_at(today: NaiveDate, days_ago: i64, hour: u32, minute: u32, second: u32) -> String {
    let day = today - Duration::days(days_ago);
    format!(
        "{}T{:02}:{:02}:{:02}Z",
        day.format("%Y-%m-%d"),
        hour % 24,
        minute % 60,
        second % 60
    )
}

fn day_at(today: NaiveDate, days_ago: i64) -> String {
    (today - Duration::days(days_ago))
        .format("%Y-%m-%d")
        .to_string()
}

fn build_session_specs() -> Vec<SessionSpec> {
    let mut specs = Vec::with_capacity(42);

    // -----------------------------------------------------------------------
    // Recent window (days_ago 1..=28, 20 sessions): heavy shift to claude_code
    // 11 claude_code @ 19 tool calls = 209
    //  3 gemini_cli  @  5 tool calls = 15
    //  3 opencode    @  7 tool calls = 21
    //  1 antigravity @  5 tool calls = 5
    //  1 cursor      @  5 tool calls = 5
    //  1 codex_cli   @  7 tool calls = 7
    // Total: 20 sessions, 262 tool calls => 13.10 tool calls/session
    // -----------------------------------------------------------------------
    let recent_claude: [(&str, ProjectKind, &str, i64, SessionScenario); 11] = [
        (
            "seed:claude_code:01",
            ProjectKind::AcmeApi,
            "Fix retry delay clamp and verify client tests",
            2,
            SessionScenario::FailToPassTest,
        ),
        (
            "seed:claude_code:02",
            ProjectKind::AcmeApi,
            "Audit backoff jitter in API client",
            4,
            SessionScenario::ReadAndEditError,
        ),
        (
            "seed:claude_code:03",
            ProjectKind::PyBilling,
            "Fix JWT leeway validation in billing auth",
            6,
            SessionScenario::FailToPassTest,
        ),
        (
            "seed:claude_code:04",
            ProjectKind::AcmeApi,
            "Refactor bearer header parser with unit tests",
            8,
            SessionScenario::HumanCorrection,
        ),
        (
            "seed:claude_code:05",
            ProjectKind::PyBilling,
            "Investigate duplicate invoice webhook handling",
            10,
            SessionScenario::ReadAndEditError,
        ),
        (
            "seed:claude_code:06",
            ProjectKind::AcmeApi,
            "Patch circuit-breaker error propagation",
            12,
            SessionScenario::ReadAndEditError,
        ),
        (
            "seed:claude_code:07",
            ProjectKind::WebConsole,
            "Polish live arena comparison table sorting",
            14,
            SessionScenario::StandardWork,
        ),
        (
            "seed:claude_code:08",
            ProjectKind::AcmeApi,
            "Harden timeout handling in acme-api client",
            17,
            SessionScenario::FailToPassTest,
        ),
        (
            "seed:claude_code:09",
            ProjectKind::PyBilling,
            "Add currency normalization for settlement batch",
            20,
            SessionScenario::ReadAndEditError,
        ),
        (
            "seed:claude_code:10",
            ProjectKind::WebConsole,
            "Update environment readiness badge colors",
            23,
            SessionScenario::StandardWork,
        ),
        (
            "seed:claude_code:11",
            ProjectKind::AcmeApi,
            "Trace connection pool exhaustion in client",
            26,
            SessionScenario::HumanCorrection,
        ),
    ];
    for (idx, (id, project, title, days_ago, scenario)) in recent_claude.into_iter().enumerate() {
        specs.push(SessionSpec {
            id,
            source_name: "claude_code",
            project,
            title,
            model: if idx % 3 == 0 {
                "claude-opus-4-5"
            } else {
                "claude-sonnet-4-5"
            },
            days_ago,
            hour: 9 + (idx as u32 % 8),
            tool_call_count: 19,
            scenario,
            input_tokens: 18_500 + (idx as i64) * 1_100,
            output_tokens: 3_200 + (idx as i64) * 240,
            cache_read_tokens: 42_000 + (idx as i64) * 1_500,
            cache_write_tokens: 4_800,
        });
    }

    type SessionTuple<'a> = (
        &'a str,
        &'a str,
        ProjectKind,
        &'a str,
        &'a str,
        i64,
        i64,
        SessionScenario,
    );

    let recent_other: [SessionTuple<'_>; 9] = [
        (
            "seed:gemini_cli:01",
            "gemini_cli",
            ProjectKind::WebConsole,
            "Inspect bundle splitting for dashboard charts",
            "gemini-2.5-pro",
            3,
            5,
            SessionScenario::StandardWork,
        ),
        (
            "seed:gemini_cli:02",
            "gemini_cli",
            ProjectKind::PyBilling,
            "Check JWT signature verification edge cases",
            "gemini-2.5-pro",
            11,
            5,
            SessionScenario::ReadAndEditError,
        ),
        (
            "seed:gemini_cli:03",
            "gemini_cli",
            ProjectKind::AcmeApi,
            "Review rate-limit header parsing in client",
            "gemini-2.5-pro",
            22,
            5,
            SessionScenario::ReadAndEditError,
        ),
        (
            "seed:opencode:01",
            "opencode",
            ProjectKind::AcmeApi,
            "Add structured error codes for API retries",
            "deepseek-v3p1",
            5,
            7,
            SessionScenario::ReadAndEditError,
        ),
        (
            "seed:opencode:02",
            "opencode",
            ProjectKind::PyBilling,
            "Verify ledger rounding on multi-line invoices",
            "deepseek-v3p1",
            15,
            7,
            SessionScenario::FailToPassTest,
        ),
        (
            "seed:opencode:03",
            "opencode",
            ProjectKind::WebConsole,
            "Fix keyboard focus ring in artifact diff modal",
            "deepseek-v3p1",
            25,
            7,
            SessionScenario::StandardWork,
        ),
        (
            "seed:antigravity:01",
            "antigravity",
            ProjectKind::WebConsole,
            "Update telemetry coverage tooltip wording",
            "gemini-3-pro",
            7,
            5,
            SessionScenario::StandardWork,
        ),
        (
            "seed:cursor:01",
            "cursor",
            ProjectKind::PyBilling,
            "Add mypy type hints to billing export",
            "claude-sonnet-4-5",
            16,
            5,
            SessionScenario::StandardWork,
        ),
        (
            "seed:codex_cli:01",
            "codex_cli",
            ProjectKind::AcmeApi,
            "Benchmark JSON serialization throughput",
            "gpt-5",
            24,
            7,
            SessionScenario::StandardWork,
        ),
    ];
    for (idx, (id, source, project, title, model, days_ago, tool_calls, scenario)) in
        recent_other.into_iter().enumerate()
    {
        specs.push(SessionSpec {
            id,
            source_name: source,
            project,
            title,
            model,
            days_ago,
            hour: 13 + (idx as u32 % 6),
            tool_call_count: tool_calls,
            scenario,
            input_tokens: 9_200 + (idx as i64) * 650,
            output_tokens: 1_900 + (idx as i64) * 180,
            cache_read_tokens: 6_400,
            cache_write_tokens: 900,
        });
    }

    // -----------------------------------------------------------------------
    // Earlier comparison window (days_ago 46..=58, 20 sessions):
    //  3 claude_code @ 24 tool calls = 72
    //  6 gemini_cli  @  6 tool calls = 36
    //  4 opencode    @  8 tool calls = 32
    //  3 antigravity @  6 tool calls = 18
    //  2 cursor      @  6 tool calls = 12
    //  2 codex_cli   @  8 tool calls = 16
    // Total: 20 sessions, 186 tool calls => 9.30 tool calls/session
    // Aggregate rises 9.30 -> 13.10 (+40.9%), while every source drops!
    // Also falls cleanly outside the recent 45-day window.
    // -----------------------------------------------------------------------
    let earlier_specs: [SessionTuple<'_>; 20] = [
        (
            "seed:claude_code:12",
            "claude_code",
            ProjectKind::AcmeApi,
            "Initial retry middleware scaffolding",
            "claude-sonnet-4-5",
            47,
            24,
            SessionScenario::ReadAndEditError,
        ),
        (
            "seed:claude_code:13",
            "claude_code",
            ProjectKind::PyBilling,
            "Implement JWT token refresh endpoint",
            "claude-sonnet-4-5",
            51,
            24,
            SessionScenario::FailToPassTest,
        ),
        (
            "seed:claude_code:14",
            "claude_code",
            ProjectKind::AcmeApi,
            "Add integration test harness for API client",
            "claude-opus-4-5",
            56,
            24,
            SessionScenario::HumanCorrection,
        ),
        (
            "seed:gemini_cli:04",
            "gemini_cli",
            ProjectKind::PyBilling,
            "Inspect invoice tax line rounding",
            "gemini-2.5-pro",
            46,
            6,
            SessionScenario::StandardWork,
        ),
        (
            "seed:gemini_cli:05",
            "gemini_cli",
            ProjectKind::AcmeApi,
            "Trace request ID header propagation",
            "gemini-2.5-pro",
            48,
            6,
            SessionScenario::ReadAndEditError,
        ),
        (
            "seed:gemini_cli:06",
            "gemini_cli",
            ProjectKind::PyBilling,
            "Add CLI flag for dry-run billing export",
            "gemini-2.5-pro",
            50,
            6,
            SessionScenario::StandardWork,
        ),
        (
            "seed:gemini_cli:07",
            "gemini_cli",
            ProjectKind::AcmeApi,
            "Document client timeout defaults",
            "gemini-2.5-pro",
            53,
            6,
            SessionScenario::StandardWork,
        ),
        (
            "seed:gemini_cli:08",
            "gemini_cli",
            ProjectKind::PyBilling,
            "Verify webhook HMAC signature check",
            "gemini-2.5-pro",
            55,
            6,
            SessionScenario::StandardWork,
        ),
        (
            "seed:gemini_cli:09",
            "gemini_cli",
            ProjectKind::AcmeApi,
            "Clean up unused client error variants",
            "gemini-2.5-pro",
            58,
            6,
            SessionScenario::StandardWork,
        ),
        (
            "seed:opencode:04",
            "opencode",
            ProjectKind::AcmeApi,
            "Add reqwest timeout config builder",
            "deepseek-v3p1",
            47,
            8,
            SessionScenario::ReadAndEditError,
        ),
        (
            "seed:opencode:05",
            "opencode",
            ProjectKind::PyBilling,
            "Refactor py-billing token claims parser",
            "deepseek-v3p1",
            50,
            8,
            SessionScenario::ReadAndEditError,
        ),
        (
            "seed:opencode:06",
            "opencode",
            ProjectKind::AcmeApi,
            "Add client metrics counter for retries",
            "deepseek-v3p1",
            54,
            8,
            SessionScenario::StandardWork,
        ),
        (
            "seed:opencode:07",
            "opencode",
            ProjectKind::PyBilling,
            "Fix zero-amount invoice edge case",
            "deepseek-v3p1",
            57,
            8,
            SessionScenario::StandardWork,
        ),
        (
            "seed:antigravity:02",
            "antigravity",
            ProjectKind::AcmeApi,
            "Draft OpenAPI client retry specification",
            "gemini-3-pro",
            49,
            6,
            SessionScenario::StandardWork,
        ),
        (
            "seed:antigravity:03",
            "antigravity",
            ProjectKind::PyBilling,
            "Review billing state machine transitions",
            "gemini-3-pro",
            52,
            6,
            SessionScenario::StandardWork,
        ),
        (
            "seed:antigravity:04",
            "antigravity",
            ProjectKind::AcmeApi,
            "Inspect client backoff constants",
            "gemini-3-pro",
            56,
            6,
            SessionScenario::StandardWork,
        ),
        (
            "seed:cursor:02",
            "cursor",
            ProjectKind::PyBilling,
            "Format billing module docstrings",
            "claude-sonnet-4-5",
            48,
            6,
            SessionScenario::StandardWork,
        ),
        (
            "seed:cursor:03",
            "cursor",
            ProjectKind::AcmeApi,
            "Add unit test for empty auth header",
            "claude-sonnet-4-5",
            54,
            6,
            SessionScenario::StandardWork,
        ),
        (
            "seed:codex_cli:02",
            "codex_cli",
            ProjectKind::AcmeApi,
            "Implement exponential backoff helper",
            "gpt-5",
            51,
            8,
            SessionScenario::StandardWork,
        ),
        (
            "seed:codex_cli:03",
            "codex_cli",
            ProjectKind::PyBilling,
            "Add pytest fixture for synthetic invoices",
            "gpt-5",
            57,
            8,
            SessionScenario::StandardWork,
        ),
    ];
    for (idx, (id, source, project, title, model, days_ago, tool_calls, scenario)) in
        earlier_specs.into_iter().enumerate()
    {
        specs.push(SessionSpec {
            id,
            source_name: source,
            project,
            title,
            model,
            days_ago,
            hour: 10 + (idx as u32 % 8),
            tool_call_count: tool_calls,
            scenario,
            input_tokens: 10_400 + (idx as i64) * 550,
            output_tokens: 2_100 + (idx as i64) * 140,
            cache_read_tokens: 12_000,
            cache_write_tokens: 1_200,
        });
    }

    // -----------------------------------------------------------------------
    // Historical tail (days_ago 84..=116, 2 sessions) so telemetry spans ~120d
    // and `web-console` exhibits a >60d returning-project gap.
    // -----------------------------------------------------------------------
    specs.push(SessionSpec {
        id: "seed:opencode:08",
        source_name: "opencode",
        project: ProjectKind::WebConsole,
        title: "Bootstrap web-console workspace layout",
        model: "deepseek-v3p1",
        days_ago: 116,
        hour: 11,
        tool_call_count: 8,
        scenario: SessionScenario::StandardWork,
        input_tokens: 11_000,
        output_tokens: 2_400,
        cache_read_tokens: 4_000,
        cache_write_tokens: 800,
    });
    specs.push(SessionSpec {
        id: "seed:claude_code:15",
        source_name: "claude_code",
        project: ProjectKind::AcmeApi,
        title: "Initialize acme-api client transport crate",
        model: "claude-sonnet-4-5",
        days_ago: 84,
        hour: 15,
        tool_call_count: 14,
        scenario: SessionScenario::ReadAndEditError,
        input_tokens: 15_200,
        output_tokens: 2_900,
        cache_read_tokens: 18_000,
        cache_write_tokens: 2_200,
    });

    specs
}

fn project_paths(project: ProjectKind) -> (&'static str, &'static str, &'static str, &'static str) {
    match project {
        ProjectKind::AcmeApi => (
            "/seed/acme-api",
            "/seed/acme-api/src/api/client.rs",
            "cargo test",
            "test result: ok. 14 passed; 0 failed",
        ),
        ProjectKind::PyBilling => (
            "/seed/py-billing",
            "/seed/py-billing/src/auth/jwt.py",
            "pytest -q",
            "4 passed in 0.18s",
        ),
        ProjectKind::WebConsole => (
            "/seed/web-console",
            "/seed/web-console/src/components/ArenaTable.tsx",
            "npm test",
            "Test Suites: 3 passed, 3 total",
        ),
    }
}

/// Language-appropriate failing test output for the `FailToPassTest` scenario.
/// The Rust `acme-api` fixture must not report a Python `AssertionError`.
fn test_failure_output(project: ProjectKind) -> String {
    match project {
        ProjectKind::AcmeApi => "test_failure: thread 'client::tests::test_retry_delay_clamp' panicked at src/api/client.rs:88:5:\nassertion failed: `(left == right)`\n  left: `1500`\n right: `100`\n  expected clamped retry delay, test failed".to_string(),
        ProjectKind::PyBilling => {
            "test_failure: AssertionError in src/auth/jwt.py — expected valid leeway window, test failed"
                .to_string()
        }
        ProjectKind::WebConsole => {
            "test_failure: Jest test failed in src/components/ArenaTable.tsx — expected sorted arena rows"
                .to_string()
        }
    }
}

type GeneratedSessionEvents = (Vec<ParsedEvent>, Vec<(i64, String, bool, String)>, i64, i64);

fn generate_events_for_session(spec: &SessionSpec, today: NaiveDate) -> GeneratedSessionEvents {
    let (root_path, primary_file, test_cmd, pass_output) = project_paths(spec.project);
    let mut events = Vec::new();
    let mut tool_calls = Vec::new();
    let mut seq = 1i64;
    let mut minute = 0u32;

    let mut next_ts = || {
        let s = ts_at(
            today,
            spec.days_ago,
            spec.hour,
            minute % 60,
            (minute * 7) % 60,
        );
        minute += 1;
        s
    };

    // Initial human prompt
    let user_prompt = match spec.scenario {
        SessionScenario::FailToPassTest => format!(
            "Investigate the failing {} suite in {}, fix the underlying bug in {}, and verify all tests pass.",
            test_cmd, root_path, primary_file
        ),
        SessionScenario::ReadAndEditError => format!(
            "Inspect {} and update the error handling path without breaking existing callers.",
            primary_file
        ),
        SessionScenario::HumanCorrection => format!(
            "Update {} to keep helper functions pure and add focused unit test coverage.",
            primary_file
        ),
        SessionScenario::StandardWork => format!(
            "Review {} for {} and apply the requested incremental improvement.",
            primary_file, spec.title
        ),
    };
    let mut user_ev = ParsedEvent::new(seq, "user", "message", user_prompt);
    user_ev.timestamp = Some(next_ts());
    events.push(user_ev);
    seq += 1;

    let mut correction_signals = 0i64;
    let mut error_signals = 0i64;

    let total_calls = spec.tool_call_count.max(1);
    for idx in 0..total_calls {
        let ts_use = next_ts();
        let ts_res = next_ts();
        let (tool_name, tool_content, is_err, result_content) = match spec.scenario {
            SessionScenario::FailToPassTest => {
                if idx == 0 {
                    (
                        "Read",
                        json!({ "file_path": primary_file }).to_string(),
                        false,
                        format!("Read 120 lines from {primary_file}"),
                    )
                } else if idx == 1 {
                    (
                        "Bash",
                        json!({ "command": test_cmd }).to_string(),
                        true,
                        test_failure_output(spec.project),
                    )
                } else if idx == 2 {
                    (
                        "Edit",
                        json!({ "file_path": primary_file, "old_string": "delay.max(MAX)", "new_string": "delay.clamp(MIN, MAX)" }).to_string(),
                        true,
                        format!(
                            "string-not-found: target snippet not found in {primary_file}; re-read surrounding lines"
                        ),
                    )
                } else if idx == 3 {
                    (
                        "Read",
                        json!({ "file_path": primary_file }).to_string(),
                        false,
                        format!("Read lines 40..95 from {primary_file}"),
                    )
                } else if idx == 4 {
                    (
                        "Edit",
                        json!({ "file_path": primary_file, "old_string": "delay_ms.max(MAX_DELAY_MS)", "new_string": "delay_ms.clamp(MIN_DELAY_MS, MAX_DELAY_MS)" }).to_string(),
                        false,
                        format!("Updated {primary_file}"),
                    )
                } else if idx == total_calls - 1 {
                    (
                        "Bash",
                        json!({ "command": test_cmd }).to_string(),
                        false,
                        pass_output.to_string(),
                    )
                } else {
                    (
                        "Read",
                        json!({ "file_path": primary_file }).to_string(),
                        false,
                        format!("Verified callers in {primary_file}"),
                    )
                }
            }
            SessionScenario::ReadAndEditError => {
                if idx % 4 == 0 {
                    (
                        "Read",
                        json!({ "file_path": primary_file }).to_string(),
                        false,
                        format!("Read 90 lines from {primary_file}"),
                    )
                } else if idx == 1 {
                    (
                        "Edit",
                        json!({ "file_path": primary_file, "old_string": "legacy_token", "new_string": "validated_token" }).to_string(),
                        true,
                        format!(
                            "string-not-found: target snippet not present in {primary_file}"
                        ),
                    )
                } else if idx == total_calls - 1 {
                    (
                        "Bash",
                        json!({ "command": test_cmd }).to_string(),
                        false,
                        pass_output.to_string(),
                    )
                } else {
                    (
                        "Grep",
                        json!({ "pattern": "parse_", "path": root_path }).to_string(),
                        false,
                        "Matched 3 call sites".to_string(),
                    )
                }
            }
            SessionScenario::HumanCorrection => {
                if idx == 0 {
                    (
                        "Read",
                        json!({ "file_path": primary_file }).to_string(),
                        false,
                        format!("Read 110 lines from {primary_file}"),
                    )
                } else if idx == 1 {
                    (
                        "Edit",
                        json!({ "file_path": primary_file, "old_string": "retry_step", "new_string": "retry_backoff" }).to_string(),
                        true,
                        format!("string-not-found: target snippet missing in {primary_file}"),
                    )
                } else if idx == total_calls - 1 {
                    (
                        "Bash",
                        json!({ "command": test_cmd }).to_string(),
                        false,
                        pass_output.to_string(),
                    )
                } else {
                    (
                        "Read",
                        json!({ "file_path": primary_file }).to_string(),
                        false,
                        format!("Checked signatures in {primary_file}"),
                    )
                }
            }
            SessionScenario::StandardWork => {
                if idx == 0 {
                    (
                        "Read",
                        json!({ "file_path": primary_file }).to_string(),
                        false,
                        format!("Read 80 lines from {primary_file}"),
                    )
                } else if idx == total_calls - 1 {
                    (
                        "Bash",
                        json!({ "command": test_cmd }).to_string(),
                        false,
                        pass_output.to_string(),
                    )
                } else if idx % 3 == 1 {
                    (
                        "Grep",
                        json!({ "pattern": "export|pub fn|def ", "path": root_path }).to_string(),
                        false,
                        "Matched 5 symbols".to_string(),
                    )
                } else {
                    (
                        "Edit",
                        json!({ "file_path": primary_file, "old_string": "todo!()", "new_string": "handled" }).to_string(),
                        false,
                        format!("Applied targeted edit to {primary_file}"),
                    )
                }
            }
        };

        if is_err {
            error_signals += 1;
        }

        let use_seq = seq;
        let mut use_ev = ParsedEvent::new(use_seq, "assistant", "tool_use", tool_content);
        use_ev.timestamp = Some(ts_use.clone());
        use_ev.model = Some(spec.model.to_string());
        use_ev.tool_name = Some(tool_name.to_string());
        use_ev.is_error = is_err;
        events.push(use_ev);
        seq += 1;

        let mut res_ev = ParsedEvent::new(seq, "tool", "tool_result", result_content);
        res_ev.timestamp = Some(ts_res);
        res_ev.tool_name = Some(tool_name.to_string());
        res_ev.is_error = is_err;
        events.push(res_ev);
        seq += 1;

        tool_calls.push((use_seq, tool_name.to_string(), is_err, ts_use));

        if matches!(spec.scenario, SessionScenario::HumanCorrection) && idx == 1 {
            correction_signals += 1;
            let mut corr_ev = ParsedEvent::new(
                seq,
                "user",
                "message",
                "No, keep the clamp helper pure and avoid adding new external dependencies.",
            );
            corr_ev.timestamp = Some(next_ts());
            events.push(corr_ev);
            seq += 1;
        }
    }

    let mut summary_ev = ParsedEvent::new(
        seq,
        "assistant",
        "message",
        format!(
            "Completed `{}` on {} ({} tool calls, verification passed).",
            spec.title, root_path, spec.tool_call_count
        ),
    );
    summary_ev.timestamp = Some(next_ts());
    summary_ev.model = Some(spec.model.to_string());
    summary_ev.input_tokens = spec.input_tokens;
    summary_ev.output_tokens = spec.output_tokens;
    summary_ev.cache_read_tokens = spec.cache_read_tokens;
    summary_ev.cache_write_tokens = spec.cache_write_tokens;
    events.push(summary_ev);

    (events, tool_calls, correction_signals, error_signals)
}

fn insert_benchmark_task(
    tx: &Transaction<'_>,
    benchmark_id: i64,
    task: &TaskSeed,
    now: &str,
) -> Result<i64> {
    let report = validate_task_parts(
        task.prompt,
        task.starter_code,
        task.verification_type,
        task.verification_spec_json,
        Some(task.reference_solution),
    );
    if !report.passed {
        return Err(anyhow!(
            "benchmark task '{}' failed validation gate: {:?}",
            task.title,
            report.errors
        ));
    }
    let constraints_json = serde_json::to_string(&task.constraints)?;
    let validation_report_json = serde_json::to_string(&report)?;
    tx.execute(
        "INSERT INTO benchmark_tasks (
            benchmark_id, title, category, difficulty, origin, source_session_id,
            prompt, starter_code, constraints_json, verification_type,
            verification_spec_json, reference_solution, validation_status,
            validation_report_json, created_at
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,'validated',?13,?14)",
        params![
            benchmark_id,
            task.title,
            task.category,
            task.difficulty,
            task.origin,
            task.source_session_id,
            task.prompt,
            task.starter_code,
            constraints_json,
            task.verification_type,
            task.verification_spec_json,
            task.reference_solution,
            validation_report_json,
            now
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

fn seed_optimizer_draft(tx: &Transaction<'_>, acme_id: i64, now: &str) -> Result<()> {
    let project = resolve_project(tx, acme_id)?;
    let bundle: EvidenceBundle = select_project_evidence(tx, &project)?;
    let target_path = "AGENTS.md";
    let title = "AGENTS.md (acme-api)";

    let first_id = bundle
        .items
        .first()
        .map(|i| i.evidence_id.as_str())
        .unwrap_or("E1");
    let second_id = bundle
        .items
        .get(1)
        .map(|i| i.evidence_id.as_str())
        .unwrap_or(first_id);
    let third_id = bundle
        .items
        .get(2)
        .map(|i| i.evidence_id.as_str())
        .unwrap_or(first_id);

    let mut content = format!(
        "# AGENTS.md — acme-api\n\n\
         Evidence-backed repository instructions derived from {} synthetic sessions.\n\n\
         ## Instructions\n\
         - Read `src/api/client.rs` in full before issuing targeted `Edit` patches so string replacements match exact context [evidence: {first_id}]\n\
         - Run `cargo test` after editing retry or header-parsing logic to verify fail-to-pass behavior [evidence: {second_id}]\n\
         - Keep retry delay helpers pure (`Ord::clamp`) without introducing new dependencies [evidence: {third_id}]\n\n\
         ## Evidence Summary\n",
        bundle.counts.sessions_scoped
    );
    for item in bundle.items.iter().take(6) {
        content.push_str(&format!(
            "- {} [{}] count={}, sessions={}: {}\n",
            item.evidence_id, item.kind, item.count, item.distinct_sessions, item.summary
        ));
    }

    let diff_text = unified_diff(None, &content, target_path);
    let token_estimate = estimate_tokens(content.chars().count()) as i64;
    let doc = ArtifactEvidenceDocument {
        evidence: bundle.clone(),
        redaction: empty_redaction_report(),
        generation: GenerationInfo {
            mode: "seed".to_string(),
            model: "deterministic-seed".to_string(),
            cache_hit: false,
            token_budget: "standard".to_string(),
            max_tokens: 1500,
            prompt_version: OPTIMIZER_PROMPT_VERSION.to_string(),
            schema_version: OPTIMIZER_SCHEMA_VERSION.to_string(),
            cache_key: "seed:acme-api:agents_md".to_string(),
            fallback_reason: None,
        },
    };
    let evidence_json = serde_json::to_string(&doc)?;

    tx.execute(
        "INSERT INTO generated_artifacts (
            project_id, artifact_type, target_path, title, content, previous_content,
            diff_text, token_estimate, evidence_json, status, created_at, applied_at
         ) VALUES (?1, 'agents_md', ?2, ?3, ?4, NULL, ?5, ?6, ?7, 'draft', ?8, NULL)",
        params![
            acme_id,
            target_path,
            title,
            content,
            diff_text,
            token_estimate,
            evidence_json,
            now
        ],
    )?;
    let artifact_id = tx.last_insert_rowid();

    tx.execute(
        "INSERT INTO artifact_evidence_links
            (artifact_id, project_id, session_id, event_id, evidence_kind, evidence_id, created_at)
         VALUES (?1, ?2, NULL, NULL, 'project', NULL, ?3)",
        params![artifact_id, acme_id, now],
    )?;
    for item in &bundle.items {
        for sid in item.session_ids.iter().take(4) {
            tx.execute(
                "INSERT INTO artifact_evidence_links
                    (artifact_id, project_id, session_id, event_id, evidence_kind, evidence_id, created_at)
                 VALUES (?1, ?2, ?3, NULL, ?4, ?5, ?6)",
                params![artifact_id, acme_id, sid, item.kind, item.evidence_id, now],
            )?;
        }
        for eid in item.event_ids.iter().take(4) {
            tx.execute(
                "INSERT INTO artifact_evidence_links
                    (artifact_id, project_id, session_id, event_id, evidence_kind, evidence_id, created_at)
                 VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6)",
                params![artifact_id, acme_id, eid, item.kind, item.evidence_id, now],
            )?;
        }
    }
    Ok(())
}

fn seed_benchmarks_and_arena(tx: &Transaction<'_>, now: &str) -> Result<()> {
    // Benchmark 1: NL-synthetic Python/JSON suite
    tx.execute(
        "INSERT INTO benchmarks (name, description, version, origin, language, created_at, updated_at)
         VALUES (?1, ?2, '1', 'synthetic', 'Python', ?3, ?3)",
        params![
            "Python & JSON Core Evaluation",
            "Synthetic deterministic benchmark covering backoff math, billing JSON normalization, and cache-ratio calculation. Synthetic test data.",
            now
        ],
    )?;
    let bench1_id = tx.last_insert_rowid();

    let bench1_tasks = [
        TaskSeed {
            title: "Exponential Backoff Sequence",
            category: "bug_fixing",
            difficulty: "easy",
            origin: "synthetic",
            source_session_id: None,
            prompt: "Given the Python helper `compute_backoff_ms(attempt: int) -> int` with base 100ms and factor 2 (`base * (2 ** attempt)`), return the exact comma-separated output of `f\"{compute_backoff_ms(0)},{compute_backoff_ms(2)},{compute_backoff_ms(3)}\"`.",
            starter_code: Some("def compute_backoff_ms(attempt: int) -> int:\n    return 100 * attempt\n"),
            constraints: vec!["Return only the comma-separated integers with no spaces."],
            verification_type: "exact_match",
            verification_spec_json: r#"{"expected":"100,400,800","trim":true,"collapse_whitespace":true}"#,
            reference_solution: "100,400,800",
        },
        TaskSeed {
            title: "Normalized Billing Summary JSON",
            category: "data_extraction",
            difficulty: "medium",
            origin: "synthetic",
            source_session_id: None,
            prompt: "Serialize the normalized billing summary object for two settled invoices (amounts 1250 and 750 cents in USD, plus one refunded invoice of 500 cents) with integer keys `settled_count`, `net_cents`, and string `currency` (uppercase ISO code). Return valid JSON only.",
            starter_code: Some("{\"settled_count\": 0, \"net_cents\": 0, \"currency\": \"\"}"),
            constraints: vec!["Exclude refunded invoices from settled_count and net_cents.", "Return strict JSON with no extra keys."],
            verification_type: "json_compare",
            verification_spec_json: r#"{"expected":{"settled_count":2,"net_cents":2000,"currency":"USD"},"required_fields":["settled_count","net_cents","currency"],"allow_extra_fields":false}"#,
            reference_solution: r#"{"settled_count":2,"net_cents":2000,"currency":"USD"}"#,
        },
        TaskSeed {
            title: "Prompt Cache Savings Ratio",
            category: "refactoring",
            difficulty: "medium",
            origin: "synthetic",
            source_session_id: None,
            prompt: "Compute the effective cache-read savings ratio `1 - (0.3 * 0.1 + 0.7 * 1.0)` for a workload where 30% of prompt tokens are cache reads billed at 10% of base input cost. Return a single decimal number.",
            starter_code: Some("0.0"),
            constraints: vec!["Return a single floating-point number accurate within 0.001."],
            verification_type: "numeric_tolerance",
            verification_spec_json: r#"{"expected":0.27,"epsilon":0.001}"#,
            reference_solution: "0.27",
        },
    ];

    let mut bench1_task_records: Vec<(i64, &str, &str, &str)> = Vec::new();
    for task in &bench1_tasks {
        let task_id = insert_benchmark_task(tx, bench1_id, task, now)?;
        bench1_task_records.push((
            task_id,
            task.verification_type,
            task.verification_spec_json,
            task.reference_solution,
        ));
    }

    // Benchmark 2: Session-derived Rust/API fix suite
    tx.execute(
        "INSERT INTO benchmarks (name, description, version, origin, language, created_at, updated_at)
         VALUES (?1, ?2, '1', 'derived', 'Rust', ?3, ?3)",
        params![
            "acme-api Session Regression Suite",
            "Session-derived Rust verification tasks extracted from acme-api fail-to-pass debugging traces.",
            now
        ],
    )?;
    let bench2_id = tx.last_insert_rowid();

    let bench2_tasks = [
        TaskSeed {
            title: "Clamp Retry Delay Helper",
            category: "bug_fixing",
            difficulty: "medium",
            origin: "derived",
            source_session_id: Some("seed:claude_code:01"),
            prompt: "In `acme-api` (`src/api/client.rs`), the retry jitter formula used `.max(MAX_DELAY_MS)` by mistake. Return the corrected one-line Rust expression that clamps `delay_ms` between `MIN_DELAY_MS` and `MAX_DELAY_MS` using `Ord::clamp`.",
            starter_code: Some("delay_ms.max(MAX_DELAY_MS)"),
            constraints: vec!["Return only the Rust expression."],
            verification_type: "exact_match",
            verification_spec_json: r#"{"expected":"delay_ms.clamp(MIN_DELAY_MS, MAX_DELAY_MS)","trim":true,"collapse_whitespace":true}"#,
            reference_solution: "delay_ms.clamp(MIN_DELAY_MS, MAX_DELAY_MS)",
        },
        TaskSeed {
            title: "Bearer Header Parser Unit Assertion",
            category: "testing",
            difficulty: "medium",
            origin: "derived",
            source_session_id: Some("seed:claude_code:08"),
            prompt: "Write a minimal Rust unit test assertion for `acme-api` that calls `parse_bearer_header(\"Bearer tok_test\")` and asserts `is_ok()` without calling `unwrap()`.",
            starter_code: Some("let _ = parse_bearer_header(\"Bearer tok_test\").unwrap();"),
            constraints: vec!["Use assert!(...) and avoid unwrap()."],
            verification_type: "regex_match",
            verification_spec_json: r#"{"must_match":["assert!","parse_bearer_header","is_ok\\(\\)"],"must_not_match":["unwrap\\(\\)"]}"#,
            reference_solution: r#"assert!(parse_bearer_header("Bearer tok_test").is_ok());"#,
        },
    ];

    for task in &bench2_tasks {
        insert_benchmark_task(tx, bench2_id, task, now)?;
    }

    // Completed 3-model Arena run against Benchmark 1
    crate::benchmarks::runner::ensure_arena_identity_columns(tx)?;
    let models_json = serde_json::to_string(&MODELS_ARENA)?;
    let bench1_identity = crate::benchmarks::runner::ExperimentIdentity {
        benchmark_id: bench1_id,
        benchmark_revision_hash: "seed-bench1".to_string(),
        task_set_hash: "seed-bench1-tasks".to_string(),
        execution_mode: "structured".to_string(),
        max_output_tokens: 512,
        max_turns: 1,
        attempts_per_task: 1,
        context_condition: "baseline".to_string(),
        full_context_hash: "baseline".to_string(),
        verifier_version: crate::benchmarks::runner::VERIFIER_VERSION.to_string(),
    };
    let bench1_identity_json = serde_json::to_string(&bench1_identity)?;
    let bench1_identity_hash = bench1_identity.identity_hash();
    tx.execute(
        "INSERT INTO arena_runs (
            benchmark_id, status, models_json, attempts_per_task, concurrency,
            max_output_tokens, spend_limit_usd, total_requests, completed_requests,
            estimated_cost_usd, started_at, finished_at, created_at,
            execution_mode, context_hash, verifier_version, identity_json, identity_hash
         ) VALUES (?1, 'completed', ?2, 1, 3, 512, 1.0, 9, 9, 0.0, ?3, ?3, ?3,
                   'structured', 'baseline', ?4, ?5, ?6)",
        params![
            bench1_id,
            models_json,
            now,
            crate::benchmarks::runner::VERIFIER_VERSION,
            bench1_identity_json,
            bench1_identity_hash
        ],
    )?;
    let run_id = tx.last_insert_rowid();

    struct ArenaFixture<'a> {
        task_idx: usize,
        model: &'a str,
        response_text: &'a str,
        input_tokens: i64,
        output_tokens: i64,
        latency_ms: i64,
    }

    let arena_fixtures = [
        // deepseek-v3p1: 3/3 passed
        ArenaFixture {
            task_idx: 0,
            model: MODELS_ARENA[0],
            response_text: "100,400,800",
            input_tokens: 410,
            output_tokens: 18,
            latency_ms: 680,
        },
        ArenaFixture {
            task_idx: 1,
            model: MODELS_ARENA[0],
            response_text: r#"{"settled_count":2,"net_cents":2000,"currency":"USD"}"#,
            input_tokens: 455,
            output_tokens: 34,
            latency_ms: 740,
        },
        ArenaFixture {
            task_idx: 2,
            model: MODELS_ARENA[0],
            response_text: "0.27",
            input_tokens: 390,
            output_tokens: 12,
            latency_ms: 710,
        },
        // qwen3-coder-480b-a35b-instruct: 2/3 passed, 1 failed
        ArenaFixture {
            task_idx: 0,
            model: MODELS_ARENA[1],
            response_text: "100,400,800",
            input_tokens: 405,
            output_tokens: 16,
            latency_ms: 520,
        },
        ArenaFixture {
            task_idx: 1,
            model: MODELS_ARENA[1],
            response_text: r#"{"settled_count":2,"net_cents":2000,"currency":"USD"}"#,
            input_tokens: 448,
            output_tokens: 32,
            latency_ms: 560,
        },
        ArenaFixture {
            task_idx: 2,
            model: MODELS_ARENA[1],
            response_text: "0.73",
            input_tokens: 385,
            output_tokens: 14,
            latency_ms: 540,
        },
        // llama-v3p3-70b-instruct: 1/3 passed, 2 failed (lowest latency)
        ArenaFixture {
            task_idx: 0,
            model: MODELS_ARENA[2],
            response_text: "100,400,800",
            input_tokens: 395,
            output_tokens: 16,
            latency_ms: 370,
        },
        ArenaFixture {
            task_idx: 1,
            model: MODELS_ARENA[2],
            response_text: r#"{"settled_count":3,"net_cents":1500,"currency":"USD"}"#,
            input_tokens: 440,
            output_tokens: 31,
            latency_ms: 410,
        },
        ArenaFixture {
            task_idx: 2,
            model: MODELS_ARENA[2],
            response_text: "0.30",
            input_tokens: 380,
            output_tokens: 12,
            latency_ms: 390,
        },
    ];

    let mut total_arena_cost = 0.0f64;
    for row in arena_fixtures {
        let (task_id, vtype, vspec_raw, ref_sol) = bench1_task_records[row.task_idx];
        let vspec: serde_json::Value = serde_json::from_str(vspec_raw)?;
        let outcome = verify(vtype, &vspec, Some(ref_sol), row.response_text);
        let status = if outcome.passed { "passed" } else { "failed" };
        let verifier_output_json = serde_json::to_string(&outcome)?;
        let cost = pricing::estimate_cost_usd(row.model, row.input_tokens, row.output_tokens, 0, 0)
            .cost_usd
            .unwrap_or(0.0);
        total_arena_cost += cost;

        tx.execute(
            "INSERT INTO arena_results (
                run_id, task_id, model, attempt, status, response_text,
                verifier_output_json, input_tokens, output_tokens, latency_ms,
                cost_usd, error_message, created_at
             ) VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, ?11)",
            params![
                run_id,
                task_id,
                row.model,
                status,
                row.response_text,
                verifier_output_json,
                row.input_tokens,
                row.output_tokens,
                row.latency_ms,
                cost,
                now
            ],
        )?;
    }

    tx.execute(
        "UPDATE arena_runs SET estimated_cost_usd = ?1 WHERE id = ?2",
        params![total_arena_cost, run_id],
    )?;

    Ok(())
}

/// Seed a personalized parametric benchmark with 6 validated tasks generated
/// from the deterministic template catalog (`templates.rs`), then a completed
/// 3-model matched Arena run with complementary pass/fail patterns so the
/// Matched Leaderboard and the Escalation Policy Simulator show real positive
/// savings in the tests.
fn seed_personalized_benchmark(tx: &Transaction<'_>, now: &str) -> Result<()> {
    const SUITE_SEED: u64 = 42;
    const TEST_TASK_COUNT: usize = 6;
    const TEST_DIFFICULTIES: [&str; TEST_TASK_COUNT] =
        ["easy", "easy", "medium", "medium", "hard", "hard"];

    // Deterministic suite selection: seeded shuffle over the 8-template catalog.
    let mut template_ids = template_ids();
    let mut rng = SeededRng::new(SUITE_SEED);
    rng.shuffle(&mut template_ids);
    template_ids.truncate(TEST_TASK_COUNT);
    let summaries: Vec<String> = template_ids
        .iter()
        .map(|id| {
            template_spec(id)
                .map(|spec| spec.summary.to_string())
                .unwrap_or_default()
        })
        .collect();
    let mut realized_capability_counts: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    for id in &template_ids {
        if let Some(spec) = template_spec(id) {
            *realized_capability_counts
                .entry(spec.capability.to_string())
                .or_insert(0) += 1;
        }
    }
    let suite_manifest = json!({
        "fingerprint_method": "deterministic",
        "fingerprint_hash": crate::tasks::sha256_hex(&format!(
            "seeded|daily_driver|{}",
            template_ids.join(",")
        )),
        "period": { "from": null, "to": null },
        "suite_type": "daily_driver",
        "requested_capability_weights": {},
        "realized_capability_counts": realized_capability_counts,
        "stress_params": {
            "duplicate_boost": false,
            "missing_field_boost": false,
            "boundary_boost": false,
            "falsy_boost": false
        },
        "evidence_summary": [
            "Synthetic test data."
        ],
        "template_version": "1",
        "seed": SUITE_SEED
    });

    tx.execute(
        "INSERT INTO benchmarks (name, description, version, origin, language, created_at, updated_at)
         VALUES (?1, ?2, '1', 'derived', 'JSON', ?3, ?3)",
        params![
            "Personalized daily driver suite",
            format!(
                "Deterministic personalized 'daily_driver' suite with {} validated parameterized tasks (seed {}). Covers: {}. Synthetic test data.\n\nGENERATION_MANIFEST_JSON:{}",
                TEST_TASK_COUNT,
                SUITE_SEED,
                summaries.join("; "),
                serde_json::to_string(&suite_manifest)?
            ),
            now
        ],
    )?;
    let benchmark_id = tx.last_insert_rowid();

    struct PersonalizedTaskRow {
        task_id: i64,
        verification_type: String,
        verification_spec_json: String,
        reference_solution: Option<String>,
        mutant_output: String,
    }

    let mut task_rows: Vec<PersonalizedTaskRow> = Vec::with_capacity(TEST_TASK_COUNT);
    for (idx, template_id) in template_ids.iter().enumerate() {
        let difficulty = TEST_DIFFICULTIES[idx];
        let seed = SUITE_SEED
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(idx as u64);
        let instance = instantiate_template(template_id, seed, difficulty)?;
        let report = verify_template_instance(&instance)?;
        if !report.reference_passed
            || report.mutants_rejected != report.mutants_checked
            || !report.task_validation_passed
        {
            return Err(anyhow!(
                "personalized task '{}' failed the template verification gate",
                instance.task.title
            ));
        }
        let mut report_json = serde_json::to_value(&report)?;
        if let Some(obj) = report_json.as_object_mut() {
            obj.insert("passed".to_string(), json!(true));
            obj.insert("validation_status".to_string(), json!("validated"));
            obj.insert("distinct_templates".to_string(), json!(TEST_TASK_COUNT));
            obj.insert("suite_type".to_string(), json!("daily_driver"));
            obj.insert("slot".to_string(), json!(idx));
            obj.insert("family".to_string(), json!(instance.family));
            obj.insert("capability".to_string(), json!(instance.capability));
        }
        let task = &instance.task;
        let category = task
            .category
            .clone()
            .unwrap_or_else(|| instance.capability.clone());
        // Task evidence is explicitly synthetic and makes no session-level
        // prevalence claims, so it never reports "100% of sessions hit every
        // friction category" with identical evidence refs.
        let mut spec_value: serde_json::Value = serde_json::from_str(&task.verification_spec_json)?;
        if let Some(spec_obj) = spec_value.as_object_mut() {
            spec_obj.insert(
                "why_generated".to_string(),
                json!({
                    "fingerprint_method": "deterministic",
                    "suite_type": "daily_driver",
                    "slot": idx,
                    "seed": seed,
                    "template_id": template_id,
                    "capability": instance.capability,
                    "evidence_summary": [
                        "Synthetic test data; synthetic evidence sample."
                    ],
                }),
            );
        }
        let verification_spec_json = serde_json::to_string(&spec_value)?;
        tx.execute(
            "INSERT INTO benchmark_tasks (
                benchmark_id, title, category, difficulty, origin, source_session_id,
                prompt, starter_code, constraints_json, verification_type,
                verification_spec_json, reference_solution, validation_status,
                validation_report_json, created_at
             ) VALUES (?1,?2,?3,?4,?5,NULL,?6,?7,?8,?9,?10,?11,'validated',?12,?13)",
            params![
                benchmark_id,
                task.title,
                category,
                difficulty,
                task.origin.clone().unwrap_or_else(|| "derived".to_string()),
                task.prompt,
                task.starter_code,
                task.constraints_json,
                task.verification_type,
                verification_spec_json,
                task.reference_solution,
                report_json.to_string(),
                now
            ],
        )?;
        let mutant_output = instance
            .mutants
            .first()
            .map(|mutant| mutant.bad_output.clone())
            .unwrap_or_default();
        task_rows.push(PersonalizedTaskRow {
            task_id: tx.last_insert_rowid(),
            verification_type: task.verification_type.clone(),
            verification_spec_json,
            reference_solution: task.reference_solution.clone(),
            mutant_output,
        });
    }

    // Completed 3-model matched Arena run over the personalized suite:
    // - deepseek-v3p1 (frontier): 6/6 passed, most expensive.
    // - qwen3-coder (daily driver): 4/6 passed, cheapest.
    // - llama-v3p3-70b: 2/6 passed, mid cost.
    // The daily driver fails only tasks the frontier passes, so escalating the
    // 2 failed tasks recovers a 6/6 simulated pass rate at a real cost saving.
    crate::benchmarks::runner::ensure_arena_identity_columns(tx)?;
    let models_json = serde_json::to_string(&MODELS_ARENA)?;
    let pers_identity = crate::benchmarks::runner::ExperimentIdentity {
        benchmark_id,
        benchmark_revision_hash: "seed-personalized".to_string(),
        task_set_hash: "seed-personalized-tasks".to_string(),
        execution_mode: "structured".to_string(),
        max_output_tokens: 512,
        max_turns: 1,
        attempts_per_task: 1,
        context_condition: "baseline".to_string(),
        full_context_hash: "baseline".to_string(),
        verifier_version: crate::benchmarks::runner::VERIFIER_VERSION.to_string(),
    };
    let pers_identity_json = serde_json::to_string(&pers_identity)?;
    let pers_identity_hash = pers_identity.identity_hash();
    tx.execute(
        "INSERT INTO arena_runs (
            benchmark_id, status, models_json, attempts_per_task, concurrency,
            max_output_tokens, spend_limit_usd, total_requests, completed_requests,
            estimated_cost_usd, started_at, finished_at, created_at,
            execution_mode, context_hash, verifier_version, identity_json, identity_hash
         ) VALUES (?1, 'completed', ?2, 1, 3, 512, 1.0, 18, 18, 0.0, ?3, ?3, ?3,
                   'structured', 'baseline', ?4, ?5, ?6)",
        params![
            benchmark_id,
            models_json,
            now,
            crate::benchmarks::runner::VERIFIER_VERSION,
            pers_identity_json,
            pers_identity_hash
        ],
    )?;
    let run_id = tx.last_insert_rowid();

    struct PersonalFixture {
        task_idx: usize,
        model: &'static str,
        passed: bool,
        input_tokens: i64,
        output_tokens: i64,
        latency_ms: i64,
    }

    let mut fixtures: Vec<PersonalFixture> =
        Vec::with_capacity(TEST_TASK_COUNT * MODELS_ARENA.len());
    for task_idx in 0..TEST_TASK_COUNT {
        // Frontier passes everything.
        fixtures.push(PersonalFixture {
            task_idx,
            model: MODELS_ARENA[0],
            passed: true,
            input_tokens: 3200,
            output_tokens: 380,
            latency_ms: 1420,
        });
        // Daily driver passes the first 4 tasks and fails the rest.
        fixtures.push(PersonalFixture {
            task_idx,
            model: MODELS_ARENA[1],
            passed: task_idx < 4,
            input_tokens: 300,
            output_tokens: 36,
            latency_ms: 520,
        });
        // Third model passes only the first 2 tasks.
        fixtures.push(PersonalFixture {
            task_idx,
            model: MODELS_ARENA[2],
            passed: task_idx < 2,
            input_tokens: 2000,
            output_tokens: 190,
            latency_ms: 380,
        });
    }

    let mut total_cost = 0.0f64;
    for fixture in fixtures {
        let row = &task_rows[fixture.task_idx];
        let response_text = if fixture.passed {
            row.reference_solution.clone().unwrap_or_default()
        } else {
            row.mutant_output.clone()
        };
        let vspec: serde_json::Value = serde_json::from_str(&row.verification_spec_json)?;
        let outcome = verify(
            &row.verification_type,
            &vspec,
            row.reference_solution.as_deref(),
            &response_text,
        );
        let status = if outcome.passed { "passed" } else { "failed" };
        let verifier_output_json = serde_json::to_string(&outcome)?;
        let cost = pricing::estimate_cost_usd(
            fixture.model,
            fixture.input_tokens,
            fixture.output_tokens,
            0,
            0,
        )
        .cost_usd
        .unwrap_or(0.0);
        total_cost += cost;
        tx.execute(
            "INSERT INTO arena_results (
                run_id, task_id, model, attempt, status, response_text,
                verifier_output_json, input_tokens, output_tokens, latency_ms,
                cost_usd, error_message, created_at
             ) VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, ?7, ?8, ?9, ?10, NULL, ?11)",
            params![
                run_id,
                row.task_id,
                fixture.model,
                status,
                response_text,
                verifier_output_json,
                fixture.input_tokens,
                fixture.output_tokens,
                fixture.latency_ms,
                cost,
                now
            ],
        )?;
    }

    tx.execute(
        "UPDATE arena_runs SET estimated_cost_usd = ?1 WHERE id = ?2",
        params![total_cost, run_id],
    )?;

    // Completed Context A/B run on the personalized suite (synthetic).
    // Baseline (no injected context) fails one hard task on both attempts
    // (5/6 tasks passed). The optimized run injects the AGENTS.md checklist
    // as system context and passes all 6/6 tasks on both attempts. Two
    // attempts per task make the run replicated, and identical run config
    // keeps it comparable, executed, informative, and valid for quality/cost.
    crate::benchmarks::apply_ab_migration(tx)?;
    crate::benchmarks::runner::ensure_arena_identity_columns(tx)?;
    const AB_ATTEMPTS: i64 = 2;
    const AB_MODEL: &str = MODELS_ARENA[1];
    let ab_models_json = serde_json::to_string(&[AB_MODEL])?;
    let ab_total_requests = (TEST_TASK_COUNT as i64) * AB_ATTEMPTS;

    // Pick a task whose mutant output actually fails verification while the
    // reference solution passes, so the seeded failure is a real verifier
    // failure and not a hard-coded status.
    let failing_task_idx = task_rows
        .iter()
        .position(|row| {
            let Ok(vspec) = serde_json::from_str::<serde_json::Value>(&row.verification_spec_json)
            else {
                return false;
            };
            let reference = row.reference_solution.as_deref().unwrap_or("");
            let reference_passes =
                verify(&row.verification_type, &vspec, Some(reference), reference).passed;
            let mutant_fails = !verify(
                &row.verification_type,
                &vspec,
                Some(reference),
                &row.mutant_output,
            )
            .passed;
            reference_passes && mutant_fails
        })
        .unwrap_or(TEST_TASK_COUNT - 1);

    let ab_context_preview = "Synthetic — AGENTS.md checklist injected as system context: read src/api/client.rs before edits, run cargo test after retry or header-parsing changes, keep retry helpers pure (Ord::clamp).";
    let ab_full_context_hash =
        crate::benchmarks::runner::compute_full_context_hash(Some(ab_context_preview));
    let ab_opt_condition = format!(
        "context:{}",
        &ab_full_context_hash[..ab_full_context_hash.len().min(16)]
    );
    let ab_base_identity = crate::benchmarks::runner::ExperimentIdentity {
        benchmark_id,
        benchmark_revision_hash: "seed-personalized".to_string(),
        task_set_hash: "seed-personalized-tasks".to_string(),
        execution_mode: "structured".to_string(),
        max_output_tokens: 512,
        max_turns: 1,
        attempts_per_task: AB_ATTEMPTS,
        context_condition: "baseline".to_string(),
        full_context_hash: "baseline".to_string(),
        verifier_version: crate::benchmarks::runner::VERIFIER_VERSION.to_string(),
    };
    let ab_base_identity_json = serde_json::to_string(&ab_base_identity)?;
    let ab_base_identity_hash = ab_base_identity.identity_hash();
    let ab_opt_identity = crate::benchmarks::runner::ExperimentIdentity {
        benchmark_id,
        benchmark_revision_hash: "seed-personalized".to_string(),
        task_set_hash: "seed-personalized-tasks".to_string(),
        execution_mode: "structured".to_string(),
        max_output_tokens: 512,
        max_turns: 1,
        attempts_per_task: AB_ATTEMPTS,
        context_condition: ab_opt_condition,
        full_context_hash: ab_full_context_hash.clone(),
        verifier_version: crate::benchmarks::runner::VERIFIER_VERSION.to_string(),
    };
    let ab_opt_identity_json = serde_json::to_string(&ab_opt_identity)?;
    let ab_opt_identity_hash = ab_opt_identity.identity_hash();

    tx.execute(
        "INSERT INTO arena_runs (
            benchmark_id, status, models_json, attempts_per_task, concurrency,
            max_output_tokens, spend_limit_usd, total_requests, completed_requests,
            estimated_cost_usd, started_at, finished_at, created_at,
            execution_mode, context_hash, verifier_version, identity_json, identity_hash
         ) VALUES (?1, 'completed', ?2, ?3, 1, 512, 1.0, ?4, ?4, 0.0, ?5, ?5, ?5,
                   'structured', 'baseline', ?6, ?7, ?8)",
        params![
            benchmark_id,
            ab_models_json,
            AB_ATTEMPTS,
            ab_total_requests,
            now,
            crate::benchmarks::runner::VERIFIER_VERSION,
            ab_base_identity_json,
            ab_base_identity_hash
        ],
    )?;
    let baseline_run_id = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO arena_runs (
            benchmark_id, status, models_json, attempts_per_task, concurrency,
            max_output_tokens, spend_limit_usd, total_requests, completed_requests,
            estimated_cost_usd, started_at, finished_at, created_at,
            execution_mode, context_hash, verifier_version, identity_json, identity_hash
         ) VALUES (?1, 'completed', ?2, ?3, 1, 512, 1.0, ?4, ?4, 0.0, ?5, ?5, ?5,
                   'structured', ?6, ?7, ?8, ?9)",
        params![
            benchmark_id,
            ab_models_json,
            AB_ATTEMPTS,
            ab_total_requests,
            now,
            ab_full_context_hash,
            crate::benchmarks::runner::VERIFIER_VERSION,
            ab_opt_identity_json,
            ab_opt_identity_hash
        ],
    )?;
    let optimized_run_id = tx.last_insert_rowid();

    let mut ab_baseline_cost = 0.0f64;
    let mut ab_optimized_cost = 0.0f64;
    for (optimized, run_id) in [(false, baseline_run_id), (true, optimized_run_id)] {
        for (task_idx, row) in task_rows.iter().enumerate() {
            let passed = optimized || task_idx != failing_task_idx;
            for attempt in 1..=AB_ATTEMPTS {
                let response_text = if passed {
                    row.reference_solution.clone().unwrap_or_default()
                } else {
                    row.mutant_output.clone()
                };
                let vspec: serde_json::Value = serde_json::from_str(&row.verification_spec_json)?;
                let outcome = verify(
                    &row.verification_type,
                    &vspec,
                    row.reference_solution.as_deref(),
                    &response_text,
                );
                let status = if outcome.passed { "passed" } else { "failed" };
                let verifier_output_json = serde_json::to_string(&outcome)?;
                // The optimized run pays a small context-overhead token cost
                // for the injected AGENTS.md checklist.
                let input_tokens = if optimized { 1480 } else { 1210 };
                let output_tokens = if passed { 96 } else { 74 };
                let latency_ms = if optimized { 690 } else { 620 };
                let cost = pricing::estimate_cost_usd(AB_MODEL, input_tokens, output_tokens, 0, 0)
                    .cost_usd
                    .unwrap_or(0.0);
                if optimized {
                    ab_optimized_cost += cost;
                } else {
                    ab_baseline_cost += cost;
                }
                tx.execute(
                    "INSERT INTO arena_results (
                        run_id, task_id, model, attempt, status, response_text,
                        verifier_output_json, input_tokens, output_tokens, latency_ms,
                        cost_usd, error_message, created_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, NULL, ?12)",
                    params![
                        run_id,
                        row.task_id,
                        AB_MODEL,
                        attempt,
                        status,
                        response_text,
                        verifier_output_json,
                        input_tokens,
                        output_tokens,
                        latency_ms,
                        cost,
                        now
                    ],
                )?;
            }
        }
    }
    tx.execute(
        "UPDATE arena_runs SET estimated_cost_usd = ?1 WHERE id = ?2",
        params![ab_baseline_cost, baseline_run_id],
    )?;
    tx.execute(
        "UPDATE arena_runs SET estimated_cost_usd = ?1 WHERE id = ?2",
        params![ab_optimized_cost, optimized_run_id],
    )?;

    let artifact_id: Option<i64> = tx
        .query_row(
            "SELECT id FROM generated_artifacts WHERE artifact_type = 'agents_md' ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    tx.execute(
        "INSERT INTO arena_ab_runs (
            benchmark_id, baseline_run_id, optimized_run_id, artifact_id,
            artifact_title, context_preview, full_context_hash, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            benchmark_id,
            baseline_run_id,
            optimized_run_id,
            artifact_id,
            "Synthetic · AGENTS.md checklist (acme-api)",
            ab_context_preview,
            ab_full_context_hash,
            now
        ],
    )?;

    Ok(())
}

fn seed_environments(
    tx: &Transaction<'_>,
    acme_id: i64,
    py_id: i64,
    acme_task_id: i64,
    py_task_id: i64,
    today: NaiveDate,
    now: &str,
) -> Result<()> {
    let required_items: Vec<String> = REQUIRED_RECONSTRUCTION_ITEMS
        .iter()
        .map(|s| (*s).to_string())
        .collect();

    // Environment 1: reconstruction-ready synthetic candidate for
    // acme-api. Its checklist is complete at the metadata level, but the
    // synthetic `/seed/acme-api` checkout does not exist on disk, so it must
    // not claim `ready` status: pre-flight execution fails with a missing
    // repository path.
    let acme_started = ts_at(today, 2, 9, 0, 0);
    let acme_ended = ts_at(today, 2, 9, 38, 0);
    let acme_checklist =
        vec![
        ChecklistItem::new(
            "developer_objective",
            "Developer objective",
            ChecklistStatus::Available,
            "Filtered human objective captured (118 characters).",
            vec!["source_session:seed:claude_code:01".to_string()],
        ),
        ChecklistItem::new(
            "repository_available",
            "Repository available",
            ChecklistStatus::Available,
            "Synthetic metadata only: no local git checkout exists at /seed/acme-api, so pre-flight execution is unavailable.",
            vec!["/seed/acme-api".to_string()],
        ),
        ChecklistItem::new(
            "programming_language",
            "Programming language",
            ChecklistStatus::Available,
            "Language: Rust.",
            vec!["Rust".to_string()],
        ),
        ChecklistItem::new(
            "historical_test_evidence",
            "Historical test evidence",
            ChecklistStatus::Available,
            "2 deterministic test run(s), 1 failure(s) and 1 fail-to-pass transition(s) recorded.",
            vec!["cargo test".to_string()],
        ),
        ChecklistItem::new(
            "starting_commit",
            "Starting commit",
            ChecklistStatus::Available,
            format!("Base commit {} recorded before session start.", &TEST_BASE_COMMIT[..12]),
            vec![TEST_BASE_COMMIT.to_string()],
        ),
        ChecklistItem::new(
            "dependency_specification",
            "Dependency specification",
            ChecklistStatus::Available,
            "Dependency/build manifests found: Cargo.toml.",
            vec!["Cargo.toml".to_string()],
        ),
        ChecklistItem::new(
            "independent_verifier",
            "Independent verifier",
            ChecklistStatus::Partial,
            "Verification command is configured (cargo test); synthetic workspace has no local checkout, so isolated execution is unavailable.",
            vec!["cargo test".to_string()],
        ),
    ];
    let acme_readiness = ReadinessSummary {
        reconstruction_ready: true,
        independently_verified: false,
        available_count: 6,
        partial_count: 1,
        missing_count: 0,
        suggested_base_commit: Some(TEST_BASE_COMMIT.to_string()),
        required_items: required_items.clone(),
    };
    let acme_spec = CandidateSpec {
        objective: Some("Investigate the failing cargo test suite in /seed/acme-api, fix the underlying bug in src/api/client.rs, and verify all tests pass.".to_string()),
        session_title: Some("Fix retry delay clamp and verify client tests".to_string()),
        source_name: Some("claude_code".to_string()),
        started_at: Some(acme_started),
        ended_at: Some(acme_ended),
        test_commands: vec!["cargo test".to_string()],
        test_runs: 2,
        test_failures: 1,
        fail_to_pass: 1,
        edit_count: 2,
        edited_files: vec!["src/api/client.rs".to_string()],
        suggested_base_commit: Some(TEST_BASE_COMMIT.to_string()),
        project_name: Some("acme-api".to_string()),
        project_root: Some("/seed/acme-api".to_string()),
        git_remote: Some("https://example.test/acme/acme-api.git".to_string()),
        manifests: vec!["Cargo.toml".to_string()],
        score: 14,
        ranking_reasons: vec![
            "local_git_repository".to_string(),
            "fail_to_pass_transitions:1".to_string(),
            "deterministic_test_runs:2".to_string(),
            "filtered_human_objective".to_string(),
        ],
    };

    tx.execute(
        "INSERT INTO environments (
            task_id, project_id, name, origin, source_session_id, repo_path,
            language, verify_cmd, base_commit, readiness_json, spec_json,
            verifier_path, checklist_json, status, docker_available,
            created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'Rust', 'cargo test', ?7, ?8, ?9, NULL, ?10, 'candidate', 0, ?11, ?11)",
        params![
            acme_task_id,
            acme_id,
            "acme-api [claude_code:01]",
            ORIGIN_RECONSTRUCTED,
            "seed:claude_code:01",
            "/seed/acme-api",
            TEST_BASE_COMMIT,
            serde_json::to_string(&acme_readiness)?,
            serde_json::to_string(&acme_spec)?,
            serde_json::to_string(&acme_checklist)?,
            now
        ],
    )?;

    // Environment 2: `candidate` (derived Python environment for py-billing)
    let py_started = ts_at(today, 6, 11, 0, 0);
    let py_ended = ts_at(today, 6, 11, 29, 0);
    let py_checklist = vec![
        ChecklistItem::new(
            "developer_objective",
            "Developer objective",
            ChecklistStatus::Available,
            "Filtered human objective captured (116 characters).",
            vec!["source_session:seed:claude_code:03".to_string()],
        ),
        ChecklistItem::new(
            "repository_available",
            "Repository available",
            ChecklistStatus::Partial,
            "Synthetic workspace metadata registered at /seed/py-billing without local git checkout.",
            vec!["/seed/py-billing".to_string()],
        ),
        ChecklistItem::new(
            "programming_language",
            "Programming language",
            ChecklistStatus::Available,
            "Language: Python.",
            vec!["Python".to_string()],
        ),
        ChecklistItem::new(
            "historical_test_evidence",
            "Historical test evidence",
            ChecklistStatus::Available,
            "2 deterministic test run(s), 1 failure(s) and 1 fail-to-pass transition(s) recorded.",
            vec!["pytest -q".to_string()],
        ),
        ChecklistItem::new(
            "starting_commit",
            "Starting commit",
            ChecklistStatus::Missing,
            "No local git repository checkout is available to pin a starting commit.",
            Vec::new(),
        ),
        ChecklistItem::new(
            "dependency_specification",
            "Dependency specification",
            ChecklistStatus::Partial,
            "Project manifest metadata exists (pyproject.toml) at synthetic path.",
            vec!["pyproject.toml".to_string()],
        ),
        ChecklistItem::new(
            "independent_verifier",
            "Independent verifier",
            ChecklistStatus::Partial,
            "Verification command is configured (pytest -q); historical test commands are evidence only.",
            vec!["pytest -q".to_string()],
        ),
    ];
    let py_readiness = ReadinessSummary {
        reconstruction_ready: false,
        independently_verified: false,
        available_count: 3,
        partial_count: 3,
        missing_count: 1,
        suggested_base_commit: None,
        required_items,
    };
    let py_spec = CandidateSpec {
        objective: Some("Investigate the failing pytest -q suite in /seed/py-billing, fix the underlying bug in src/auth/jwt.py, and verify all tests pass.".to_string()),
        session_title: Some("Fix JWT leeway validation in billing auth".to_string()),
        source_name: Some("claude_code".to_string()),
        started_at: Some(py_started),
        ended_at: Some(py_ended),
        test_commands: vec!["pytest -q".to_string()],
        test_runs: 2,
        test_failures: 1,
        fail_to_pass: 1,
        edit_count: 2,
        edited_files: vec!["src/auth/jwt.py".to_string()],
        suggested_base_commit: None,
        project_name: Some("py-billing".to_string()),
        project_root: Some("/seed/py-billing".to_string()),
        git_remote: Some("https://example.test/acme/py-billing.git".to_string()),
        manifests: vec!["pyproject.toml".to_string()],
        score: 10,
        ranking_reasons: vec![
            "fail_to_pass_transitions:1".to_string(),
            "deterministic_test_runs:2".to_string(),
            "filtered_human_objective".to_string(),
            "project_manifest_metadata".to_string(),
        ],
    };

    tx.execute(
        "INSERT INTO environments (
            task_id, project_id, name, origin, source_session_id, repo_path,
            language, verify_cmd, base_commit, readiness_json, spec_json,
            verifier_path, checklist_json, status, docker_available,
            created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'Python', 'pytest -q', NULL, ?7, ?8, NULL, ?9, 'candidate', 0, ?10, ?10)",
        params![
            py_task_id,
            py_id,
            "py-billing [claude_code:03]",
            ORIGIN_DERIVED,
            "seed:claude_code:03",
            "/seed/py-billing",
            serde_json::to_string(&py_readiness)?,
            serde_json::to_string(&py_spec)?,
            serde_json::to_string(&py_checklist)?,
            now
        ],
    )?;

    Ok(())
}

/// Synthetic commits for the Trends page. The workspace has no git folders, so the
/// commits are stored directly and kept across git refreshes.
fn seed_trend_repos(
    tx: &Transaction<'_>,
    acme_id: i64,
    py_id: i64,
    web_id: i64,
    today: NaiveDate,
) -> Result<()> {
    let mut seed = 0x9e37_79b9u64;
    for (name, project_id, count, gap) in [
        ("acme-api", acme_id, 14, 2),
        ("py-billing", py_id, 9, 3),
        ("web-console", web_id, 7, 4),
    ] {
        let mut commits: Vec<(String, i64)> = (0..count)
            .map(|i| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                let hash = format!("{:07x}", (seed >> 24) & 0x0fff_ffff);
                let days_ago = 1 + i * gap;
                let at = crate::activity::parse_timestamp_secs(&ts_at(
                    today,
                    days_ago,
                    14,
                    (i * 7) as u32,
                    0,
                ))
                .unwrap_or(0);
                (hash, at)
            })
            .collect();
        commits.sort_by_key(|(_, at)| *at);
        let payload = json!({
            "name": name,
            "projects": [project_id],
            "commits": commits,
        });
        tx.execute(
            "INSERT OR REPLACE INTO trend_repos (repo, stamp, payload) VALUES (?1, 'seed', ?2)",
            params![format!("seed:{name}"), payload.to_string()],
        )?;
    }
    Ok(())
}

/// `palinex seed-test-data`. It needs an explicit database path, so it never
/// writes to the history of a real user.
pub fn run() -> Result<()> {
    let path = std::env::var("PALINEX_DB_PATH")
        .ok()
        .filter(|path| !path.trim().is_empty())
        .context("seed-test-data needs PALINEX_DB_PATH")?;
    seed(std::path::Path::new(&path))
}

/// Fill the database at `path`, for the tests of the app.
pub fn seed(path: &std::path::Path) -> Result<()> {
    let db = crate::database::Database::open(path)?;
    let mut conn = db.conn.lock().unwrap();
    seed_test_workspace(&mut conn)
}

/// Run the engine without the app, for the end-to-end tests. The first line
/// says where every route is. The second says where commands reach the engine,
/// as in the app.
pub async fn run_engine(args: &[String]) -> Result<()> {
    use crate::engine::{lock, Engine, Options, Started};

    let path = std::env::var("PALINEX_DB_PATH").context("test-engine needs PALINEX_DB_PATH")?;
    let path = std::path::Path::new(&path);
    let options = Options {
        db: crate::database::Database::open(path)?,
        config: crate::config::AppConfig::load()?,
        check_first: !args.iter().any(|a| a == "--no-scan"),
        app: None,
    };
    let engine = match Engine::start(options).await? {
        Started::Running(engine) => engine,
        Started::AlreadyOpen(port) => {
            println!("already open at {port}");
            return Ok(());
        }
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let commands = lock::holder(path).context("the engine has no lock")?.port;
    println!("routes http://{}", listener.local_addr()?);
    println!("commands http://127.0.0.1:{commands}");
    axum::serve(listener, engine.router.clone()).await?;
    Ok(())
}

/// Fill the database in one transaction. A database with sessions stays as it is.
fn seed_test_workspace(conn: &mut rusqlite::Connection) -> Result<()> {
    let existing_sessions: i64 =
        conn.query_row("SELECT COUNT(*) FROM sessions", [], |r| r.get(0))?;
    if existing_sessions > 0 {
        return Ok(());
    }

    ensure_runtime_columns(conn)?;

    let today = Utc::now().date_naive();
    let now = Utc::now().to_rfc3339();
    let specs = build_session_specs();

    let tx = conn.transaction()?;

    // 1. Sources (6 sources)
    for (name, root) in [
        ("claude_code", "/seed/sources/claude_code"),
        ("opencode", "/seed/sources/opencode"),
        ("gemini_cli", "/seed/sources/gemini_cli"),
        ("antigravity", "/seed/sources/antigravity"),
        ("cursor", "/seed/sources/cursor"),
        ("codex_cli", "/seed/sources/codex_cli"),
    ] {
        tx.execute(
            "INSERT OR IGNORE INTO sources (name, root_path, detected, last_scanned_at)
             VALUES (?1, ?2, 1, ?3)",
            params![name, root, now],
        )?;
    }

    // 2. Synthetic projects (3 projects) + project_identity
    tx.execute(
        "INSERT INTO projects (
            name, root_path, git_remote, primary_language, manifests_json,
            has_agents_md, has_claude_md, created_at, updated_at
         ) VALUES ('acme-api', '/seed/acme-api', 'https://example.test/acme/acme-api.git',
                   'Rust', '[\"Cargo.toml\"]', 0, 0, ?1, ?1)",
        params![now],
    )?;
    let acme_id = tx.last_insert_rowid();

    tx.execute(
        "INSERT INTO projects (
            name, root_path, git_remote, primary_language, manifests_json,
            has_agents_md, has_claude_md, created_at, updated_at
         ) VALUES ('py-billing', '/seed/py-billing', 'https://example.test/acme/py-billing.git',
                   'Python', '[\"pyproject.toml\"]', 0, 1, ?1, ?1)",
        params![now],
    )?;
    let py_id = tx.last_insert_rowid();

    tx.execute(
        "INSERT INTO projects (
            name, root_path, git_remote, primary_language, manifests_json,
            has_agents_md, has_claude_md, created_at, updated_at
         ) VALUES ('web-console', '/seed/web-console', 'https://example.test/acme/web-console.git',
                   'TypeScript', '[\"package.json\"]', 1, 0, ?1, ?1)",
        params![now],
    )?;
    let web_id = tx.last_insert_rowid();

    for (pid, key) in [
        (acme_id, "seed:acme-api"),
        (py_id, "seed:py-billing"),
        (web_id, "seed:web-console"),
    ] {
        tx.execute(
            "INSERT OR IGNORE INTO project_identity (
                project_id, canonical_project_id, canonical_key, identity_reason,
                identity_confidence, worktree_parent_id, updated_at
             ) VALUES (?1, ?1, ?2, 'root_path', 1.0, NULL, ?3)",
            params![pid, key, now],
        )?;
    }

    // 3. Synthetic sessions, events, tool_calls, model_usage, and provenance
    for spec in &specs {
        let project_id = match spec.project {
            ProjectKind::AcmeApi => acme_id,
            ProjectKind::PyBilling => py_id,
            ProjectKind::WebConsole => web_id,
        };
        let (root_path, _, _, _) = project_paths(spec.project);
        let (parsed_events, tool_calls, correction_signals, error_signals) =
            generate_events_for_session(spec, today);

        let started_at = parsed_events
            .first()
            .and_then(|e| e.timestamp.clone())
            .unwrap_or_else(|| ts_at(today, spec.days_ago, spec.hour, 0, 0));
        let ended_at = parsed_events
            .last()
            .and_then(|e| e.timestamp.clone())
            .unwrap_or_else(|| ts_at(today, spec.days_ago, spec.hour, 30, 0));
        let user_turns = parsed_events.iter().filter(|e| e.role == "user").count() as i64;
        let assistant_turns = parsed_events
            .iter()
            .filter(|e| e.role == "assistant")
            .count() as i64;
        let message_count = parsed_events.len() as i64;

        let estimate = pricing::estimate_cost_usd(
            spec.model,
            spec.input_tokens,
            spec.output_tokens,
            spec.cache_read_tokens,
            spec.cache_write_tokens,
        );
        let cost_usd = estimate.cost_usd.unwrap_or(0.0);

        tx.execute(
            "INSERT INTO sessions (
                id, source_name, project_id, file_path, title, cwd, primary_model,
                started_at, ended_at, message_count, user_turns, assistant_turns,
                tool_call_count, input_tokens, output_tokens, cache_read_tokens,
                cache_write_tokens, estimated_cost_usd, correction_signals, error_signals,
                raw_meta_json, project_provenance, project_confidence
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, ?11, ?12,
                ?13, ?14, ?15, ?16,
                ?17, ?18, ?19, ?20,
                '{\"synthetic\":true}', 'explicit_cwd', 1.0
             )",
            params![
                spec.id,
                spec.source_name,
                project_id,
                format!("/seed/transcripts/{}.jsonl", spec.id.replace(':', "_")),
                spec.title,
                root_path,
                spec.model,
                started_at,
                ended_at,
                message_count,
                user_turns,
                assistant_turns,
                spec.tool_call_count,
                spec.input_tokens,
                spec.output_tokens,
                spec.cache_read_tokens,
                spec.cache_write_tokens,
                cost_usd,
                correction_signals,
                error_signals
            ],
        )?;

        let mut event_ids = Vec::with_capacity(parsed_events.len());
        for ev in &parsed_events {
            tx.execute(
                "INSERT INTO events (
                    session_id, seq, timestamp, role, event_type, model, content,
                    tool_name, is_error, input_tokens, output_tokens,
                    cache_read_tokens, cache_write_tokens
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13)",
                params![
                    spec.id,
                    ev.seq,
                    ev.timestamp,
                    ev.role,
                    ev.event_type,
                    ev.model,
                    ev.content,
                    ev.tool_name,
                    if ev.is_error { 1 } else { 0 },
                    ev.input_tokens,
                    ev.output_tokens,
                    ev.cache_read_tokens,
                    ev.cache_write_tokens
                ],
            )?;
            event_ids.push(tx.last_insert_rowid());
        }

        for (event_seq, tool_name, is_err, ts) in tool_calls {
            tx.execute(
                "INSERT INTO tool_calls (session_id, event_seq, tool_name, is_error, timestamp)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    spec.id,
                    event_seq,
                    tool_name,
                    if is_err { 1 } else { 0 },
                    ts
                ],
            )?;
        }

        let day = day_at(today, spec.days_ago);
        tx.execute(
            "INSERT INTO model_usage (
                session_id, model, day, input_tokens, output_tokens,
                cache_read_tokens, cache_write_tokens, turns, estimated_cost_usd,
                pricing_source, pricing_version, pricing_status, pricing_coverage
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            params![
                spec.id,
                spec.model,
                day,
                spec.input_tokens,
                spec.output_tokens,
                spec.cache_read_tokens,
                spec.cache_write_tokens,
                assistant_turns,
                cost_usd,
                estimate.pricing_source,
                estimate.pricing_version,
                estimate.pricing_status,
                estimate.pricing_coverage
            ],
        )?;

        write_session_provenance(&tx, spec.id, spec.source_name, &parsed_events, &event_ids)?;
    }

    // 4. Synthetic tasks (aligns workload category weights on the leaderboard)
    let task_defs = [
        (
            acme_id,
            "seed:task:acme:clamp",
            "seed:claude_code:01",
            "Fix retry delay clamp in API client",
            "bug_fixing",
            "medium",
            "verified_pass",
        ),
        (
            py_id,
            "seed:task:py:jwt",
            "seed:claude_code:03",
            "Fix JWT leeway validation in billing auth",
            "bug_fixing",
            "medium",
            "verified_pass",
        ),
        (
            py_id,
            "seed:task:py:summary",
            "seed:claude_code:09",
            "Normalize multi-currency settlement summary",
            "data_extraction",
            "medium",
            "verified_pass",
        ),
        (
            acme_id,
            "seed:task:acme:cache",
            "seed:claude_code:04",
            "Refactor bearer header parser and cache accounting",
            "refactoring",
            "medium",
            "verified_pass",
        ),
        (
            web_id,
            "seed:task:web:arena",
            "seed:claude_code:07",
            "Add deterministic sorting tests for arena table",
            "testing",
            "easy",
            "verified_pass",
        ),
    ];
    let mut acme_task_id = 0i64;
    let mut py_task_id = 0i64;
    for (idx, (pid, task_key, sid, title, category, complexity, status)) in
        task_defs.into_iter().enumerate()
    {
        tx.execute(
            "INSERT INTO tasks (
                project_id, title, objective, category, complexity, status,
                verification_coverage, created_at, updated_at, task_key, session_id, source_name
             ) VALUES (?1, ?2, ?2, ?3, ?4, ?5, 1.0, ?6, ?6, ?7, ?8, 'claude_code')",
            params![pid, title, category, complexity, status, now, task_key, sid],
        )?;
        let tid = tx.last_insert_rowid();
        tx.execute(
            "INSERT OR IGNORE INTO task_sessions (task_id, session_id) VALUES (?1, ?2)",
            params![tid, sid],
        )?;
        if idx == 0 {
            acme_task_id = tid;
        } else if idx == 1 {
            py_task_id = tid;
        }
    }

    // 5. Pre-generated optimizer draft (`AGENTS.md` for `acme-api`)
    seed_optimizer_draft(&tx, acme_id, &now)?;

    // 6. 2 validated benchmarks + 1 completed 3-model Arena run
    seed_benchmarks_and_arena(&tx, &now)?;

    // 7. Personalized parametric benchmark + matched 3-model Arena run
    seed_personalized_benchmark(&tx, &now)?;

    // 8. 2 environments (reconstruction-ready synthetic candidate and derived candidate)
    seed_environments(&tx, acme_id, py_id, acme_task_id, py_task_id, today, &now)?;

    // 9. Synthetic commits for the Trends page.
    seed_trend_repos(&tx, acme_id, py_id, web_id, today)?;
    tx.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES ('trend_repos_read', '1')",
        [],
    )?;

    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::benchmarks::leaderboard::{
        get_leaderboard_with_mode, LEADERBOARD_MODE_EXPLORATORY, LEADERBOARD_MODE_MATCHED,
    };
    use crate::benchmarks::runner::{get_ab_run_detail, list_ab_runs};
    use crate::date_range::DateRange;
    use crate::environments::discovery::{list_environments, summarize_inventory};
    use crate::insights::{get_insights, InsightFilter};
    use crate::optimizer::context::analyze_project;

    const MIGRATIONS: [&str; 9] = [
        include_str!("../migrations/001_initial.sql"),
        include_str!("../migrations/002_analytics.sql"),
        include_str!("../migrations/003_analytics_indexes.sql"),
        include_str!("../migrations/004_telemetry_integrity.sql"),
        include_str!("../migrations/005_semantic_intelligence.sql"),
        include_str!("../migrations/006_optimizer_artifacts.sql"),
        include_str!("../migrations/007_benchmarks_arena.sql"),
        include_str!("../migrations/008_environments_lab.sql"),
        include_str!("../migrations/018_trends.sql"),
    ];

    fn setup_memory_db() -> Connection {
        let conn = Connection::open_in_memory().expect("open in-memory sqlite db");
        for sql in MIGRATIONS {
            conn.execute_batch(sql).expect("apply migration");
        }
        crate::database::ensure_environment_execution_columns(&conn).expect("env columns");
        conn
    }

    fn count_rows(conn: &Connection, table: &str) -> i64 {
        conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .expect("count rows")
    }

    #[test]
    fn seed_test_workspace_is_idempotent_and_populates_all_surfaces() {
        let mut conn = setup_memory_db();

        seed_test_workspace(&mut conn).expect("first seed_test_workspace call");

        assert_eq!(count_rows(&conn, "projects"), 3);
        assert_eq!(count_rows(&conn, "sources"), 6);
        assert_eq!(count_rows(&conn, "sessions"), 42);
        assert!(count_rows(&conn, "events") > 500);
        assert_eq!(count_rows(&conn, "model_usage"), 42);
        assert_eq!(count_rows(&conn, "generated_artifacts"), 1);
        assert_eq!(count_rows(&conn, "benchmarks"), 3);
        assert_eq!(count_rows(&conn, "benchmark_tasks"), 11);
        assert_eq!(count_rows(&conn, "arena_runs"), 4);
        assert_eq!(count_rows(&conn, "arena_results"), 51);
        assert_eq!(count_rows(&conn, "arena_ab_runs"), 1);
        assert_eq!(count_rows(&conn, "environments"), 2);

        // The seeded Context A/B run must be listed, completed, and show a
        // positive optimized-vs-baseline pass-rate delta with every
        // evaluation-integrity pill green.
        let ab_summaries = list_ab_runs(&conn).expect("list_ab_runs");
        assert!(
            !ab_summaries.is_empty(),
            "the workspace must have at least 1 Context A/B run"
        );
        let ab = &ab_summaries[0];
        assert_eq!(ab.status, "completed");
        assert!(ab.optimized_pass_rate > ab.baseline_pass_rate);
        assert!(
            ab.context_preview
                .as_deref()
                .unwrap_or("")
                .starts_with("Synthetic"),
            "context preview must say that the data is synthetic"
        );
        let ab_detail = get_ab_run_detail(&conn, ab.id)
            .expect("ab run detail")
            .expect("seeded ab run must have a detail row");
        assert!(ab_detail.integrity.executed);
        assert!(ab_detail.integrity.comparable);
        assert!(ab_detail.integrity.informative);
        assert!(ab_detail.integrity.replicated);
        assert!(ab_detail.integrity.quality_comparison_valid);
        assert!(ab_detail.integrity.cost_comparison_valid);
        assert_eq!(ab_detail.matched_evaluated_tasks, 6);
        assert_eq!(ab_detail.baseline_run.attempts_per_task, 2);
        assert_eq!(ab_detail.optimized_run.attempts_per_task, 2);

        // Verify idempotency on second call.
        let events_before = count_rows(&conn, "events");
        seed_test_workspace(&mut conn).expect("second seed_test_workspace call");
        assert_eq!(count_rows(&conn, "projects"), 3);
        assert_eq!(count_rows(&conn, "sessions"), 42);
        assert_eq!(count_rows(&conn, "events"), events_before);
        assert_eq!(count_rows(&conn, "model_usage"), 42);
        assert_eq!(count_rows(&conn, "generated_artifacts"), 1);
        assert_eq!(count_rows(&conn, "benchmarks"), 3);
        assert_eq!(count_rows(&conn, "benchmark_tasks"), 11);
        assert_eq!(count_rows(&conn, "arena_runs"), 4);
        assert_eq!(count_rows(&conn, "arena_results"), 51);
        assert_eq!(count_rows(&conn, "arena_ab_runs"), 1);
        assert_eq!(count_rows(&conn, "environments"), 2);

        // Verify Simpson's paradox is surfaced in insights.
        let findings = get_insights(&conn, &DateRange::default(), &InsightFilter::default())
            .expect("compute insights");
        let simpson = findings
            .iter()
            .find(|f| f.insight_type == "tool_calls_per_session_change")
            .expect("expected tool_calls_per_session_change finding");
        assert!(simpson.composition_effect);

        // Verify optimizer sees repeated reads and recurring errors for acme-api.
        let acme_id: i64 = conn
            .query_row("SELECT id FROM projects WHERE name = 'acme-api'", [], |r| {
                r.get(0)
            })
            .expect("acme-api project id");
        let analysis = analyze_project(&conn, acme_id).expect("analyze acme-api");
        assert!(analysis.counts.repeated_read_files > 0);
        assert!(analysis.counts.recurring_error_patterns > 0);
        assert_eq!(analysis.existing_artifacts, 1);

        // Verify Personal Leaderboard renders recommendations across the 3 Fireworks models.
        let lb = get_leaderboard_with_mode(&conn, None, None, LEADERBOARD_MODE_EXPLORATORY)
            .expect("compute exploratory leaderboard");
        assert_eq!(lb.models.len(), 3);
        assert!(lb.recommendations.best_quality.is_some());
        assert!(lb.recommendations.lowest_latency.is_some());
        assert!(lb.recommendations.open_weight_best.is_some());

        // Verify the Matched Leaderboard and Escalation Policy Simulator show
        // real positive savings in the tests.
        let matched = get_leaderboard_with_mode(&conn, None, None, LEADERBOARD_MODE_MATCHED)
            .expect("compute matched leaderboard");
        assert_eq!(matched.mode, "matched");
        assert!(matched.matched_caveat.is_none());
        assert_eq!(matched.matched_tasks.as_ref().map(|t| t.len()), Some(9));
        let sim = matched
            .escalation_simulation
            .as_ref()
            .expect("escalation simulation must be present in matched mode");
        assert_eq!(sim.always_frontier_model, MODELS_ARENA[0]);
        assert_eq!(sim.daily_driver_model, MODELS_ARENA[1]);
        assert_eq!(sim.escalation_model, MODELS_ARENA[0]);
        assert_eq!(sim.matched_tasks.len(), 9);
        assert!(sim.always_frontier_pass_rate > 0.99);
        assert!(sim.simulated_pass_rate > 0.99);
        assert!(sim.always_frontier_cost_usd > 0.0);
        assert!(sim.simulated_cost_usd > 0.0);
        assert!(
            sim.simulated_cost_usd < sim.always_frontier_cost_usd,
            "escalation policy must cost less than always-frontier"
        );
        assert!(sim.estimated_cost_reduction_pct > 0.0);
        // Personalized benchmark itself: 6 validated parametric tasks.
        let personalized_tasks: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM benchmark_tasks WHERE benchmark_id = (SELECT id FROM benchmarks WHERE name = 'Personalized daily driver suite') AND validation_status = 'validated'",
                [],
                |r| r.get(0),
            )
            .expect("count personalized tasks");
        assert_eq!(personalized_tasks, 6);

        // Verify Environments Lab lists both ready and candidate environments cleanly.
        let envs = list_environments(&conn, None).expect("list environments");
        assert_eq!(envs.len(), 2);
        let summary = summarize_inventory(&envs);
        assert_eq!(summary.discovered_candidates, 2);
        assert_eq!(summary.reconstruction_ready, 1);
    }
}
