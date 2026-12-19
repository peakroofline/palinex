//! Regression tests and the 15-query evaluation harness for task-aware
//! context retrieval. All data comes from the synthetic multi-area fixture
//! in `tests/fixtures/context_retrieval/multi_area_project.json`.

use super::assembler::{assemble_task_handoff, render_handoff_markdown};
use super::eval::{evaluate_retrieval, load_retrieval_fixture, RetrievalEvalQuery};
use super::query::{retrieve_context, tokenize, ContextBudget, ContextQuery};
use crate::adapters::test_support::memory_db;
use rusqlite::{params, Connection};
use std::collections::HashSet;

const FIXTURE: &str =
    include_str!("../../tests/fixtures/context_retrieval/multi_area_project.json");

const FORBIDDEN_FOR_PROJECT_A: &[&str] = &[
    "checkout.py",
    "checkout-legacy",
    "b:legacy-1",
    "wJalrXUtnFEMI",
    "sk-SYNTHFIXTUREKEY000123456",
    "ops@synthetic-fixture.example",
];

fn seeded_db() -> Connection {
    let conn = memory_db();
    let summary = load_retrieval_fixture(&conn, FIXTURE).expect("load fixture");
    assert_eq!(summary.projects, 2);
    assert!(summary.sessions >= 10);
    assert!(summary.events >= 70);
    conn
}

fn query(task: Option<&str>, relevant_paths: &[&str], budget: ContextBudget) -> ContextQuery {
    ContextQuery {
        project_id: 1,
        task: task.map(str::to_string),
        source_session_id: None,
        relevant_paths: relevant_paths.iter().map(|p| p.to_string()).collect(),
        branch: None,
        budget,
        include_stale: false,
        project_root: None,
    }
}

fn eval_query(
    name: &str,
    task: Option<&str>,
    relevant_paths: &[&str],
    expected_markers: &[&str],
    critical_constraints: &[&str],
) -> RetrievalEvalQuery {
    RetrievalEvalQuery {
        name: name.to_string(),
        task: task.map(str::to_string),
        relevant_paths: relevant_paths.iter().map(|p| p.to_string()).collect(),
        expected_markers: expected_markers.iter().map(|m| m.to_string()).collect(),
        critical_constraints: critical_constraints.iter().map(|m| m.to_string()).collect(),
        forbidden_markers: FORBIDDEN_FOR_PROJECT_A
            .iter()
            .map(|m| m.to_string())
            .collect(),
        budget: ContextBudget::Standard,
        include_stale: false,
    }
}

/// Fifteen independently specified retrieval queries across the five work
/// areas (arena/leaderboard, frontend, project intelligence, database
/// migrations, Windows build environment) plus a project-level fallback.
fn fifteen_queries() -> Vec<RetrievalEvalQuery> {
    vec![
        // 1. Arena / leaderboard tie-break.
        eval_query(
            "leaderboard_tiebreak",
            Some("Fix the tie-break by request latency in the leaderboard ranking"),
            &["src/benchmarks/leaderboard.rs"],
            &["leaderboard.rs"],
            &["vcvars64.bat"],
        ),
        // 2. Arena / leaderboard schema version.
        eval_query(
            "leaderboard_schema_version",
            Some("Bump the benchmark schema version constant for the leaderboard schema"),
            &["src/benchmarks/schema.rs"],
            &["schema.rs"],
            &["vcvars64.bat"],
        ),
        // 3. Arena / benchmark runner + release verification command.
        eval_query(
            "runner_release_verification",
            Some("Add a release profile optimization for the benchmark runner and run cargo test --release"),
            &["src/benchmarks/runner.rs"],
            &["runner.rs", "cargo test --release"],
            &["vcvars64.bat"],
        ),
        // 4. Frontend / leaderboard table rendering.
        eval_query(
            "ui_table_render",
            Some("Fix the leaderboard table rendering in ui/app.js"),
            &["ui/app.js"],
            &["app.js", "index.html"],
            &[],
        ),
        // 5. Frontend / CSS layout overflow.
        eval_query(
            "ui_css_overflow",
            Some("Tighten the CSS layout overflow for the dashboard panels"),
            &["ui/styles.css"],
            &["styles.css"],
            &[],
        ),
        // 6. Frontend / chart wiring.
        eval_query(
            "ui_chart_series",
            Some("Wire the ECharts series in ui/app.js"),
            &["ui/app.js"],
            &["app.js"],
            &[],
        ),
        // 7. Project intelligence / canonical resolution.
        eval_query(
            "project_intel_resolution",
            Some("Refactor canonical project resolution in src/project_intel.rs"),
            &["src/project_intel.rs"],
            &["project_intel.rs"],
            &["vcvars64.bat"],
        ),
        // 8. Project intelligence / aggregation.
        eval_query(
            "project_intel_aggregation",
            Some("Fix project_intel aggregation and canonical project id mapping in src/project_intel.rs"),
            &["src/project_intel.rs"],
            &["project_intel.rs"],
            &["vcvars64.bat"],
        ),
        // 9. Database migrations / index on events.
        eval_query(
            "migration_events_index",
            Some("Add an index on events session_id seq to the migrations SQL schema"),
            &["migrations/001_initial.sql"],
            &["001_initial.sql"],
            &["vcvars64.bat"],
        ),
        // 10. Database migrations / FTS5 trigger.
        eval_query(
            "migration_fts_trigger",
            Some("Fix the FTS5 trigger indexing in migrations/001_initial.sql"),
            &["migrations/001_initial.sql"],
            &["001_initial.sql"],
            &["vcvars64.bat"],
        ),
        // 11. Database / SQLITE_OPEN_READ_ONLY debugging.
        eval_query(
            "sqlite_open_read_only",
            Some("Debug SQLITE_OPEN_READ_ONLY failure when opening external databases in src/database.rs"),
            &["src/database.rs"],
            &["SQLITE_OPEN_READ_ONLY", "database.rs"],
            &["vcvars64.bat"],
        ),
        // 12. Rust compile error identifier with module path.
        eval_query(
            "e0425_benchmarks_module",
            Some("Fix E0425 unresolved function in benchmarks::leaderboard"),
            &[],
            &["E0425", "leaderboard"],
            &["vcvars64.bat"],
        ),
        // 13. Windows build environment prerequisite.
        eval_query(
            "windows_msvc_release_tests",
            Some("Run the Windows MSVC release test suite"),
            &[],
            &["vcvars64.bat", "cargo test --release"],
            &["vcvars64.bat"],
        ),
        // 14. Frontend syntax check command.
        eval_query(
            "node_check_app_js",
            Some("Run node --check on ui/app.js before pushing"),
            &["ui/app.js"],
            &["app.js", "node --check"],
            &[],
        ),
        // 15. Fallback: no task specified.
        eval_query(
            "project_level_fallback",
            None,
            &[],
            &["cargo test --release", "vcvars64.bat"],
            &["vcvars64.bat"],
        ),
    ]
}

// ---------------------------------------------------------------------------
// Evaluation harness (15 queries)
// ---------------------------------------------------------------------------

#[test]
fn fifteen_query_evaluation_meets_quality_bar() {
    let conn = seeded_db();
    let queries = fifteen_queries();
    assert_eq!(queries.len(), 15);
    let results = evaluate_retrieval(&conn, 1, &queries).expect("evaluate");
    assert_eq!(results.len(), 15);

    let mut recall5_sum = 0.0;
    let mut recall10_sum = 0.0;
    let mut irrelevant_sum = 0.0;
    for r in &results {
        assert_eq!(
            r.forbidden_marker_hits, 0,
            "query {} leaked forbidden evidence",
            r.name
        );
        assert_eq!(
            r.critical_constraint_recall, 1.0,
            "query {} lost a critical constraint",
            r.name
        );
        assert!(
            r.recall_at_5 >= 0.5,
            "query {} recall@5 was {}",
            r.name,
            r.recall_at_5
        );
        assert!(
            r.recall_at_10 >= 0.5,
            "query {} recall@10 was {}",
            r.name,
            r.recall_at_10
        );
        assert!(
            r.irrelevant_inclusion_rate <= 0.6,
            "query {} irrelevant rate was {}",
            r.name,
            r.irrelevant_inclusion_rate
        );
        assert!(
            r.estimated_tokens <= r.budget_target_tokens + 80,
            "query {} exceeded its budget: {} > {}",
            r.name,
            r.estimated_tokens,
            r.budget_target_tokens
        );
        assert!(
            r.latency_ms < 5_000,
            "query {} took {} ms",
            r.name,
            r.latency_ms
        );
        assert!(r.selected_count > 0, "query {} selected nothing", r.name);
        recall5_sum += r.recall_at_5;
        recall10_sum += r.recall_at_10;
        irrelevant_sum += r.irrelevant_inclusion_rate;

        if r.name == "project_level_fallback" {
            assert!(r.fallback_used, "fallback query must use fallback");
        } else {
            assert!(
                !r.fallback_used,
                "task query {} unexpectedly used fallback",
                r.name
            );
        }
    }
    let n = results.len() as f64;
    assert!(
        recall5_sum / n >= 0.75,
        "average recall@5 too low: {}",
        recall5_sum / n
    );
    assert!(
        recall10_sum / n >= 0.8,
        "average recall@10 too low: {}",
        recall10_sum / n
    );
    assert!(
        irrelevant_sum / n <= 0.4,
        "average irrelevant rate too high: {}",
        irrelevant_sum / n
    );
}

#[test]
fn distinct_component_queries_yield_materially_different_evidence() {
    let conn = seeded_db();
    let bench = retrieve_context(
        &conn,
        &query(
            Some("Fix the tie-break by request latency in the leaderboard ranking"),
            &["src/benchmarks/leaderboard.rs"],
            ContextBudget::Standard,
        ),
    )
    .expect("bench query");
    let ui = retrieve_context(
        &conn,
        &query(
            Some("Fix the leaderboard table rendering in ui/app.js"),
            &["ui/app.js"],
            ContextBudget::Standard,
        ),
    )
    .expect("ui query");

    let bench_top: Vec<String> = bench
        .items
        .iter()
        .take(5)
        .map(|i| i.content.to_ascii_lowercase())
        .collect();
    let ui_top: Vec<String> = ui
        .items
        .iter()
        .take(5)
        .map(|i| i.content.to_ascii_lowercase())
        .collect();

    assert!(bench_top.iter().any(|c| c.contains("leaderboard.rs")));
    // Adjacent benchmark-runner evidence is retrievable within the top 10.
    assert!(bench
        .items
        .iter()
        .take(10)
        .any(|i| i.content.contains("runner.rs")));
    assert!(ui_top.iter().any(|c| c.contains("app.js")));
    assert!(ui_top.iter().any(|c| c.contains("index.html")));

    // The top evidence sets differ materially.
    let overlap = bench_top.iter().filter(|c| ui_top.contains(c)).count();
    assert!(
        overlap <= 1,
        "bench and ui top-5 evidence overlapped too much: {overlap} shared"
    );
    assert_ne!(bench_top, ui_top);
}

#[test]
fn project_wide_build_requirement_available_for_every_task() {
    let conn = seeded_db();
    // Even a UI-only task keeps the independently confirmed project-wide
    // Windows build prerequisite and user constraints.
    let handoff = assemble_task_handoff(
        &conn,
        &query(
            Some("Tighten the CSS layout overflow for the dashboard panels"),
            &["ui/styles.css"],
            ContextBudget::Standard,
        ),
    )
    .expect("assemble");
    let md = handoff.markdown.to_ascii_lowercase();
    assert!(
        md.contains("vcvars64.bat"),
        "missing vcvars64.bat prerequisite"
    );
    assert!(md.contains("do not introduce a vector database"));
    assert!(md.contains("sqlite only"));
    assert!(!md.contains("c:\\repos\\arena-mono"));
}

// ---------------------------------------------------------------------------
// Isolation, redaction and scoping
// ---------------------------------------------------------------------------

#[test]
fn zero_cross_project_evidence_and_secret_redaction() {
    let conn = seeded_db();

    // Project A query that looks like Project B's task must not retrieve
    // Project B evidence.
    let ctx = retrieve_context(
        &conn,
        &query(
            Some("Fix the checkout flow pytest src/checkout.py Python 3.9 shim"),
            &["src/checkout.py"],
            ContextBudget::Standard,
        ),
    )
    .expect("retrieve");
    assert_eq!(ctx.project_id, 1);
    for item in &ctx.items {
        assert_eq!(item.project_id, 1);
        let hay = format!("{} {} {}", item.content, item.title, item.paths.join(" "));
        assert!(!hay.contains("checkout.py"), "leaked B evidence: {hay}");
        assert!(!hay.contains("checkout-legacy"));
        assert!(!hay.contains("pytest"));
        if let Some(sid) = &item.session_id {
            assert!(!sid.starts_with("b:"), "leaked B session {sid}");
        }
    }

    // Project B query must not retrieve Project A evidence.
    let ctx_b = ContextQuery {
        project_id: 2,
        task: Some("leaderboard ranking cargo test --release".to_string()),
        ..ContextQuery::default()
    };
    let b = retrieve_context(&conn, &ctx_b).expect("retrieve B");
    assert_eq!(b.project_id, 2);
    for item in &b.items {
        assert_eq!(item.project_id, 2);
        let hay = format!("{} {}", item.content, item.paths.join(" "));
        assert!(!hay.contains("leaderboard.rs"));
        assert!(!hay.contains("cargo test"));
        assert!(!hay.contains("vcvars64.bat"));
    }

    // Secret-like values in Project A are redacted in the assembled handoff,
    // including the authoritative constraint that contains them.
    let secret_handoff = assemble_task_handoff(
        &conn,
        &query(
            Some("Rotate the deploy key for the deployment docs"),
            &[],
            ContextBudget::Detailed,
        ),
    )
    .expect("assemble secret");
    assert!(!secret_handoff
        .markdown
        .contains("sk-SYNTHFIXTUREKEY000123456"));
    assert!(!secret_handoff
        .markdown
        .contains("ops@synthetic-fixture.example"));
    assert!(secret_handoff.markdown.contains("[REDACTED_API_KEY"));
    assert!(secret_handoff.markdown.contains("[REDACTED_EMAIL"));

    // Project B's credential assignment is redacted in Project B's handoff.
    let b_handoff = assemble_task_handoff(
        &conn,
        &ContextQuery {
            project_id: 2,
            task: Some("Fix the checkout flow in src/checkout.py".to_string()),
            budget: ContextBudget::Detailed,
            ..ContextQuery::default()
        },
    )
    .expect("assemble B");
    assert!(!b_handoff.markdown.contains("wJalrXUtnFEMI"));
    assert!(b_handoff.markdown.contains("[REDACTED_"));

    // Repo-relative paths are preserved (Windows absolute paths rewritten).
    let path_ctx = retrieve_context(
        &conn,
        &query(
            Some("benchmark runner read"),
            &["src/benchmarks/runner.rs"],
            ContextBudget::Standard,
        ),
    )
    .expect("path query");
    assert!(path_ctx
        .items
        .iter()
        .any(|i| i.content.contains("src/benchmarks/runner.rs")));
    for item in &path_ctx.items {
        assert!(
            !item.content.contains("C:\\repos\\arena-mono"),
            "absolute repo path leaked: {}",
            item.content
        );
        assert!(
            !item.content.contains("c:/repos/arena-mono"),
            "absolute repo path leaked: {}",
            item.content
        );
    }
}

#[test]
fn continuation_summaries_are_excluded() {
    let conn = seeded_db();
    let ctx = retrieve_context(
        &conn,
        &query(
            Some("leaderboard ranking half done continuation summary"),
            &["src/benchmarks/leaderboard.rs"],
            ContextBudget::Detailed,
        ),
    )
    .expect("retrieve");
    for item in &ctx.items {
        assert!(
            !item
                .content
                .to_ascii_lowercase()
                .contains("this session is being continued"),
            "continuation summary leaked into retrieval: {}",
            item.content
        );
    }
}

#[test]
fn canonical_project_identity_scopes_alias_sessions() {
    let conn = seeded_db();
    conn.execute(
        "INSERT INTO projects (id, name, root_path, created_at, updated_at)
         VALUES (3, 'arena-mono-worktree', 'C:\\repos\\arena-mono-wt', '2026-12-01', '2026-12-01')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_identity (
            project_id, canonical_project_id, canonical_key, identity_reason,
            identity_confidence, updated_at
         ) VALUES (3, 1, 'git-remote:arena-mono', 'worktree', 1.0, '2026-12-01')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO sessions (id, source_name, project_id, title, started_at, ended_at)
         VALUES ('a:alias-1', 'claude_code', 3, 'Worktree session', '2026-12-17T09:00:00Z', '2026-12-17T09:10:00Z')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO events (session_id, seq, timestamp, role, event_type, content)
         VALUES ('a:alias-1', 1, '2026-12-17T09:00:00Z', 'user', 'message',
                 'Worktree builds must keep the leaderboard cache key stable.')",
        [],
    )
    .unwrap();

    // Querying via the alias id resolves to the canonical project and sees
    // evidence from both the canonical sessions and the alias session.
    let via_alias = retrieve_context(
        &conn,
        &query(
            Some("leaderboard cache key worktree"),
            &[],
            ContextBudget::Standard,
        ),
    )
    .expect("via canonical");
    let alias_ctx = retrieve_context(
        &conn,
        &ContextQuery {
            project_id: 3,
            task: Some("leaderboard cache key worktree".to_string()),
            budget: ContextBudget::Standard,
            ..ContextQuery::default()
        },
    )
    .expect("via alias");
    assert_eq!(alias_ctx.project_id, 1);
    // Both the canonical id and the alias id resolve to the same merged
    // scope (canonical sessions plus alias identity rows).
    assert_eq!(
        alias_ctx.scoped_session_count,
        via_alias.scoped_session_count
    );
    assert!(alias_ctx.scoped_session_count >= 10);
    for item in &alias_ctx.items {
        assert_eq!(item.project_id, 1);
        assert!(!item
            .session_id
            .as_deref()
            .map(|s| s.starts_with("b:"))
            .unwrap_or(false));
    }
    assert!(alias_ctx
        .items
        .iter()
        .any(|i| i.content.to_ascii_lowercase().contains("worktree")));
    // Project B stays out of scope.
    assert!(!alias_ctx
        .items
        .iter()
        .any(|i| i.content.contains("checkout.py")));
}

// ---------------------------------------------------------------------------
// Freshness checks against the resolved project root
// ---------------------------------------------------------------------------

#[test]
fn freshness_checks_use_project_root_and_flag_stale_files() {
    let conn = seeded_db();
    let root = std::env::temp_dir().join(format!(
        "palinex-context-retrieval-test-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src").join("benchmarks")).unwrap();
    std::fs::write(
        root.join("src").join("benchmarks").join("leaderboard.rs"),
        "fn rank() {}\n",
    )
    .unwrap();
    // schema.rs is intentionally absent to trigger a stale reference.

    let mut q = query(
        Some("Update the leaderboard ranking and schema"),
        &["src/benchmarks/leaderboard.rs"],
        ContextBudget::Detailed,
    );
    q.project_root = Some(root.clone());
    let ctx = retrieve_context(&conn, &q).expect("retrieve with root");
    let leaderboard = ctx
        .items
        .iter()
        .find(|i| i.kind == "file_activity" && i.content.contains("leaderboard.rs"))
        .expect("leaderboard file item");
    assert_eq!(leaderboard.available_on_disk, Some(true));
    let schema = ctx
        .items
        .iter()
        .find(|i| i.kind == "file_activity" && i.content.contains("schema.rs"))
        .expect("schema file item");
    assert_eq!(schema.available_on_disk, Some(false));
    assert!(schema.stale);

    // Default: missing file excluded from the handoff, warning recorded.
    let handoff = assemble_task_handoff(&conn, &q).expect("assemble");
    assert!(handoff.stats.stale_warning_count >= 1);
    assert_eq!(
        handoff.stats.stale_warning_count,
        handoff.stale_warnings.len()
    );
    assert!(
        !handoff
            .sections
            .iter()
            .filter(|s| s.kind == "files")
            .flat_map(|s| s.entries.iter())
            .any(|e| e.text.contains("schema.rs")),
        "stale file should be excluded when include_stale is false"
    );

    // include_stale = true keeps the missing file and warns about it.
    let mut q_stale = q.clone();
    q_stale.include_stale = true;
    let handoff_stale = assemble_task_handoff(&conn, &q_stale).expect("assemble stale");
    assert!(handoff_stale
        .sections
        .iter()
        .filter(|s| s.kind == "files")
        .flat_map(|s| s.entries.iter())
        .any(|e| e.text.contains("schema.rs")));
    assert!(handoff_stale
        .stale_warnings
        .iter()
        .any(|w| w.contains("schema.rs")));

    let _ = std::fs::remove_dir_all(&root);
}

// ---------------------------------------------------------------------------
// Budgets, dedup and deterministic rendering
// ---------------------------------------------------------------------------

#[test]
fn budget_tiers_scale_and_never_truncate_commands() {
    let conn = seeded_db();
    let task = Some(
        "Add a release profile optimization for the benchmark runner and run cargo test --release",
    );
    let compact = assemble_task_handoff(
        &conn,
        &query(task, &["src/benchmarks/runner.rs"], ContextBudget::Compact),
    )
    .expect("compact");
    let standard = assemble_task_handoff(
        &conn,
        &query(task, &["src/benchmarks/runner.rs"], ContextBudget::Standard),
    )
    .expect("standard");
    let detailed = assemble_task_handoff(
        &conn,
        &query(task, &["src/benchmarks/runner.rs"], ContextBudget::Detailed),
    )
    .expect("detailed");

    assert!(compact.stats.estimated_tokens <= compact.budget_target_tokens + 80);
    assert!(standard.stats.estimated_tokens <= standard.budget_target_tokens + 80);
    assert!(detailed.stats.estimated_tokens <= detailed.budget_target_tokens + 80);
    assert!(compact.stats.estimated_tokens <= standard.stats.estimated_tokens + 20);
    assert!(standard.stats.estimated_tokens <= detailed.stats.estimated_tokens + 20);
    assert!(compact.stats.selected_count <= standard.stats.selected_count);
    assert!(standard.stats.selected_count <= detailed.stats.selected_count);
    assert!(compact.stats.estimated_tokens < detailed.stats.estimated_tokens);

    // Every command entry is complete: either the whole command text is
    // present or the entry is absent. No truncation marker in protected
    // sections.
    for handoff in [&compact, &standard, &detailed] {
        for section in &handoff.sections {
            if matches!(
                section.kind.as_str(),
                "commands" | "files" | "constraints" | "failures"
            ) {
                for entry in &section.entries {
                    assert!(
                        !entry.text.contains("..."),
                        "protected entry appears truncated: {}",
                        entry.text
                    );
                    assert_eq!(
                        entry.text.matches('`').count() % 2,
                        0,
                        "unbalanced code span in entry: {}",
                        entry.text
                    );
                }
            }
        }
    }

    // Tiny explicit budget still keeps commands, paths and constraints
    // whole or drops them.
    let tiny = assemble_task_handoff(
        &conn,
        &query(
            task,
            &["src/benchmarks/runner.rs"],
            ContextBudget::ExplicitTokens(140),
        ),
    )
    .expect("tiny");
    assert_eq!(tiny.budget_target_tokens, 140);
    assert!(tiny.stats.estimated_tokens <= 140 + 80);
    for section in &tiny.sections {
        for entry in &section.entries {
            let protected = matches!(
                entry.item_kind.as_str(),
                "constraint"
                    | "environment_prerequisite"
                    | "verified_command"
                    | "observed_command"
                    | "failed_command"
                    | "error_recovery"
                    | "file_activity"
                    | "instruction_file"
            );
            if protected {
                assert!(
                    !entry.text.contains("..."),
                    "protected entry truncated under tiny budget: {}",
                    entry.text
                );
            }
        }
    }
}

#[test]
fn statements_are_deduplicated_across_sections() {
    let conn = seeded_db();
    for q in fifteen_queries() {
        let handoff = assemble_task_handoff(
            &conn,
            &ContextQuery {
                project_id: 1,
                task: q.task.clone(),
                relevant_paths: q.relevant_paths.clone(),
                budget: ContextBudget::Detailed,
                ..ContextQuery::default()
            },
        )
        .expect("assemble");
        let texts: Vec<String> = handoff
            .sections
            .iter()
            .flat_map(|s| s.entries.iter())
            .map(|e| e.text.to_ascii_lowercase())
            .collect();
        for i in 0..texts.len() {
            for j in (i + 1)..texts.len() {
                assert_ne!(texts[i], texts[j], "exact duplicate entry: {}", texts[i]);
                let a: HashSet<String> = tokenize(&texts[i]).into_iter().collect();
                let b: HashSet<String> = tokenize(&texts[j]).into_iter().collect();
                let union = a.union(&b).count();
                if union > 0 {
                    let inter = a.intersection(&b).count() as f64;
                    let jaccard = inter / union as f64;
                    assert!(
                        jaccard < 0.8,
                        "near-duplicate entries (jaccard {jaccard}): `{}` vs `{}`",
                        texts[i],
                        texts[j]
                    );
                }
            }
        }
        assert_eq!(
            handoff.stats.candidate_count,
            handoff.stats.selected_count + handoff.stats.omitted_count
        );
    }
}

#[test]
fn render_handoff_markdown_is_deterministic_and_labels_estimate() {
    let conn = seeded_db();
    let handoff = assemble_task_handoff(
        &conn,
        &query(
            Some("Fix the leaderboard table rendering in ui/app.js"),
            &["ui/app.js"],
            ContextBudget::Standard,
        ),
    )
    .expect("assemble");
    let rendered_a = render_handoff_markdown(&handoff);
    let rendered_b = render_handoff_markdown(&handoff);
    assert_eq!(rendered_a, rendered_b);
    assert_eq!(rendered_a, handoff.markdown);
    assert!(handoff.markdown.contains("not provider-exact"));
    assert!(handoff
        .stats
        .token_estimate_note
        .contains("not provider-exact"));
    assert!(handoff.markdown.contains("Mode: task-aware retrieval"));
    assert!(!handoff.stats.evidence_refs.is_empty());
    let actual_estimate = handoff.markdown.chars().count().div_ceil(4);
    let diff = (handoff.stats.estimated_tokens as i64 - actual_estimate as i64).abs();
    assert!(
        diff <= 2,
        "estimated_tokens {} too far from rendered estimate {}",
        handoff.stats.estimated_tokens,
        actual_estimate
    );
}

// ---------------------------------------------------------------------------
// Failure handling / fallback
// ---------------------------------------------------------------------------

#[test]
fn fallback_is_conservative_and_never_fabricates() {
    let conn = seeded_db();
    for task in [None, Some(""), Some("zzzzunrelated xyzzy quux")] {
        let q = query(task, &[], ContextBudget::Standard);
        let ctx = retrieve_context(&conn, &q).expect("retrieve");
        assert!(ctx.fallback_used, "task {:?} should use fallback", task);
        let handoff = assemble_task_handoff(&conn, &q).expect("assemble");
        assert!(handoff.fallback_used);
        assert!(handoff.stats.fallback_used);
        assert!(handoff.markdown.contains("project-level fallback"));
        // Project-level facts remain available, nothing invented.
        assert!(handoff.markdown.contains("cargo test --release"));
        assert!(handoff.markdown.contains("vcvars64.bat"));
        assert!(!handoff.markdown.contains("checkout.py"));
        assert!(!handoff.markdown.contains("sk-SYNTHFIXTUREKEY"));
    }
}

#[test]
fn unknown_project_is_an_error() {
    let conn = seeded_db();
    let q = ContextQuery {
        project_id: 9999,
        ..ContextQuery::default()
    };
    assert!(retrieve_context(&conn, &q).is_err());
    assert!(assemble_task_handoff(&conn, &q).is_err());
}

// ---------------------------------------------------------------------------
// Outcome accounting
// ---------------------------------------------------------------------------

#[test]
fn verified_commands_require_confirmed_success() {
    let conn = seeded_db();
    // Add an unconfirmed verification command with no tool result.
    conn.execute(
        "INSERT INTO sessions (id, source_name, project_id, title, started_at)
         VALUES ('a:unconf-1', 'claude_code', 1, 'Unconfirmed build', '2026-12-17T10:00:00Z')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO events (session_id, seq, timestamp, role, event_type, content, tool_name)
         VALUES ('a:unconf-1', 1, '2026-12-17T10:00:10Z', 'assistant', 'tool_use',
                 '{\"command\":\"cargo build --release\"}', 'Bash')",
        [],
    )
    .unwrap();

    let ctx = retrieve_context(
        &conn,
        &query(
            Some("release build cargo build --release"),
            &[],
            ContextBudget::Detailed,
        ),
    )
    .expect("retrieve");

    let cargo_test_verified = ctx
        .items
        .iter()
        .find(|i| i.kind == "verified_command" && i.content == "cargo test --release");
    assert!(
        cargo_test_verified.is_some(),
        "cargo test --release should be verified"
    );
    let node_cmd = ctx
        .items
        .iter()
        .find(|i| i.content == "node --check ui/app.js")
        .expect("node --check item");
    assert_ne!(
        node_cmd.kind, "verified_command",
        "non-verification command must not be promoted to verified"
    );

    let unconfirmed = ctx
        .items
        .iter()
        .find(|i| i.content == "cargo build --release")
        .expect("cargo build item");
    assert_ne!(
        unconfirmed.kind, "verified_command",
        "unconfirmed command must never be promoted to verified"
    );
    assert_eq!(unconfirmed.outcome.as_deref(), Some("observed"));

    for item in &ctx.items {
        if item.kind == "verified_command" {
            assert_eq!(item.outcome.as_deref(), Some("confirmed_success"));
        }
    }

    // Environment prerequisite: independently confirmed across sessions.
    let env = ctx
        .items
        .iter()
        .find(|i| i.kind == "environment_prerequisite")
        .expect("environment prerequisite item");
    assert!(env.authoritative);
    assert!(env.content.contains("vcvars64.bat"));
    assert!(env.session_count >= 2);

    // Error recovery is recorded for the command that failed then passed.
    assert!(ctx
        .items
        .iter()
        .any(|i| i.kind == "error_recovery" && i.content.contains("cargo test --release")));
}

// ---------------------------------------------------------------------------
// Tokenization
// ---------------------------------------------------------------------------

#[test]
fn tokenizer_handles_technical_identifiers_and_stop_words() {
    let terms = tokenize(
        "Fix the runner.rs and camelCase PascalCase snake_case_name \
         benchmarks::leaderboard finish_reason=length E0425 \
         SQLITE_OPEN_READ_ONLY cargo test --release vcvars64.bat",
    );
    let has = |t: &str| terms.iter().any(|x| x == t);
    // Stop words removed from plain prose.
    assert!(!has("the"));
    assert!(!has("fix"));
    assert!(!has("and"));
    // Filenames and extensions.
    assert!(has("runner.rs"));
    assert!(has("runner"));
    assert!(has("vcvars64.bat"));
    assert!(has("vcvars64"));
    // camelCase / PascalCase / snake_case.
    assert!(has("camel"));
    assert!(has("case"));
    assert!(has("pascal"));
    assert!(has("snake_case_name"));
    assert!(has("snake"));
    assert!(has("name"));
    // Rust module path.
    assert!(has("benchmarks"));
    assert!(has("leaderboard"));
    // key=value and CLI flags.
    assert!(has("finish_reason"));
    assert!(has("reason"));
    assert!(has("length"));
    assert!(has("release"));
    // Error identifiers.
    assert!(has("e0425"));
    assert!(has("sqlite_open_read_only"));
    assert!(has("sqlite"));
    assert!(has("read"));
    // Generic words not present in technical identifiers stay filtered.
    assert!(!terms.contains(&"test".to_string()));
}

// ---------------------------------------------------------------------------
// Optional project_memory table support
// ---------------------------------------------------------------------------

#[test]
fn project_memory_is_used_only_when_table_exists_and_scoped() {
    let conn = seeded_db();
    // Before the table exists retrieval still works.
    let before = retrieve_context(
        &conn,
        &query(Some("leaderboard tie-break"), &[], ContextBudget::Standard),
    )
    .expect("retrieve before memory table");
    assert!(!before.items.iter().any(|i| i.kind == "project_memory"));

    // Simulate the later migration.
    conn.execute_batch(
        "CREATE TABLE project_memory (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            project_id INTEGER NOT NULL,
            kind TEXT NOT NULL DEFAULT 'note',
            content TEXT NOT NULL,
            session_id TEXT,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
         );",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_memory (project_id, kind, content, created_at, updated_at)
         VALUES (1, 'decision', 'Leaderboard tie-break uses p95 request latency, not mean.', '2026-12-17', '2026-12-17')",
        params![],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_memory (project_id, kind, content, created_at, updated_at)
         VALUES (2, 'decision', 'Checkout uses Stripe webhooks only.', '2026-12-17', '2026-12-17')",
        params![],
    )
    .unwrap();

    let after = retrieve_context(
        &conn,
        &query(
            Some("leaderboard tie-break latency"),
            &[],
            ContextBudget::Standard,
        ),
    )
    .expect("retrieve after memory table");
    let memory_items: Vec<_> = after
        .items
        .iter()
        .filter(|i| i.kind == "project_memory")
        .collect();
    assert_eq!(memory_items.len(), 1);
    assert!(memory_items[0].content.contains("p95 request latency"));
    assert!(memory_items[0].evidence_refs[0].starts_with("memory:"));
    assert!(!memory_items[0].content.contains("Stripe"));
}

#[test]
fn project_memory_matches_migration_012_schema() {
    let conn = seeded_db();
    // Mirror the full project_memory table shape from migration 012.
    conn.execute_batch(
        "CREATE TABLE project_memory (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            canonical_project_id INTEGER NOT NULL,
            knowledge_key TEXT NOT NULL,
            kind TEXT NOT NULL,
            normalized_content TEXT NOT NULL,
            display_content TEXT NOT NULL,
            evidence_count INTEGER NOT NULL DEFAULT 1,
            distinct_session_count INTEGER NOT NULL DEFAULT 1,
            first_observed_at TEXT,
            last_observed_at TEXT,
            last_confirmed_at TEXT,
            confidence TEXT NOT NULL DEFAULT 'medium',
            freshness_state TEXT NOT NULL DEFAULT 'observed',
            user_confirmation_state TEXT NOT NULL DEFAULT 'none',
            superseded_by TEXT,
            extraction_version INTEGER NOT NULL DEFAULT 1,
            relevant_paths_json TEXT NOT NULL DEFAULT '[]',
            environment_scope TEXT NOT NULL DEFAULT 'project',
            evidence_hash TEXT NOT NULL,
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL,
            UNIQUE(canonical_project_id, knowledge_key)
         );",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_memory (
            canonical_project_id, knowledge_key, kind, normalized_content, display_content,
            evidence_count, distinct_session_count, last_confirmed_at, freshness_state,
            relevant_paths_json, environment_scope, evidence_hash, created_at, updated_at
         ) VALUES (
            1, 'leaderboard-tiebreak', 'decision',
            'leaderboard tie-break uses p95 request latency',
            'Leaderboard tie-break uses p95 request latency, not the mean.',
            3, 3, '2026-12-17T10:00:00Z', 'confirmed',
            '[\"src/benchmarks/leaderboard.rs\"]', 'project', 'hash-1',
            '2026-12-17T10:00:00Z', '2026-12-17T10:00:00Z'
         )",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_memory (
            canonical_project_id, knowledge_key, kind, normalized_content, display_content,
            freshness_state, superseded_by, relevant_paths_json, evidence_hash,
            created_at, updated_at
         ) VALUES (
            1, 'leaderboard-old', 'decision',
            'leaderboard tie-break uses mean latency',
            'Leaderboard tie-break uses mean latency (superseded guidance).',
            'superseded', 'leaderboard-tiebreak', '[]', 'hash-2',
            '2026-12-01T10:00:00Z', '2026-12-01T10:00:00Z'
         )",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO project_memory (
            canonical_project_id, knowledge_key, kind, normalized_content, display_content,
            relevant_paths_json, evidence_hash, created_at, updated_at
         ) VALUES (
            2, 'checkout-webhooks', 'decision',
            'checkout uses Stripe webhooks only',
            'Checkout uses Stripe webhooks only.',
            '[]', 'hash-3', '2026-12-17T10:00:00Z', '2026-12-17T10:00:00Z'
         )",
        [],
    )
    .unwrap();

    let ctx = retrieve_context(
        &conn,
        &query(
            Some("leaderboard tie-break latency in src/benchmarks/leaderboard.rs"),
            &["src/benchmarks/leaderboard.rs"],
            ContextBudget::Standard,
        ),
    )
    .expect("retrieve");
    let memory_items: Vec<_> = ctx
        .items
        .iter()
        .filter(|i| i.kind == "project_memory")
        .collect();
    assert_eq!(
        memory_items.len(),
        1,
        "only the active project-1 memory row"
    );
    let mem = memory_items[0];
    assert!(mem.content.contains("p95 request latency"));
    assert!(!mem.content.contains("superseded"));
    assert!(!mem.content.contains("Stripe"));
    assert_eq!(mem.session_count, 3);
    assert!(mem
        .paths
        .iter()
        .any(|p| p == "src/benchmarks/leaderboard.rs"));
    assert!(mem
        .ranking_reasons
        .iter()
        .any(|r| r.starts_with("path overlap")));
    assert!(mem.title.contains("[confirmed]"));
}

#[test]
fn ranking_reasons_are_human_readable_and_inspectable() {
    let conn = seeded_db();
    let ctx = retrieve_context(
        &conn,
        &query(
            Some("Fix the tie-break by request latency in the leaderboard ranking"),
            &["src/benchmarks/leaderboard.rs"],
            ContextBudget::Standard,
        ),
    )
    .expect("retrieve");
    assert!(!ctx.items.is_empty());
    for item in &ctx.items {
        assert!(!item.ranking_reasons.is_empty(), "item missing reasons");
        assert!(item.score >= 0.0);
        assert_eq!(item.project_id, 1);
    }
    let top = &ctx.items[0];
    assert!(top
        .ranking_reasons
        .iter()
        .any(|r| r.starts_with("task term overlap") || r.starts_with("exact symbol")));
    // Every recommendation has inspectable evidence refs or is the
    // objective/instruction/memory row with its own reference.
    for item in ctx.items.iter().filter(|i| i.kind != "instruction_file") {
        assert!(
            !item.evidence_refs.is_empty(),
            "item without evidence refs: {} {}",
            item.kind,
            item.title
        );
    }
}

// ---------------------------------------------------------------------------
// Regression tests: task-aware environment prerequisites, verified commands,
// probe-prompt filtering
// ---------------------------------------------------------------------------

#[test]
fn task_aware_handoff_keeps_env_prerequisite_and_verified_command_under_command_flood() {
    let conn = seeded_db();
    // Add 32 alphabetically earlier shell commands (all observed with
    // confirmed success) that would otherwise evict the environment
    // prerequisite and verified commands from the bounded command list.
    conn.execute(
        "INSERT INTO sessions (id, source_name, project_id, title, started_at)
         VALUES ('a:noise-1', 'claude_code', 1, 'Shell noise', '2026-12-17T11:00:00Z')",
        [],
    )
    .unwrap();
    let mut seq = 0i64;
    for i in 0..32 {
        let cmd = format!("$env:NOISE_{i}=1 && a_cmd_{i:02} --list");
        seq += 1;
        conn.execute(
            "INSERT INTO events (session_id, seq, timestamp, role, event_type, content, tool_name)
             VALUES ('a:noise-1', ?1, '2026-12-17T11:00:00Z', 'assistant', 'tool_use', ?2, 'Bash')",
            params![seq, format!("{{\"command\":\"{cmd}\"}}")],
        )
        .unwrap();
        seq += 1;
        conn.execute(
            "INSERT INTO events (session_id, seq, timestamp, role, event_type, content, tool_name)
             VALUES ('a:noise-1', ?1, '2026-12-17T11:00:01Z', 'tool', 'tool_result', 'ok', 'Bash')",
            params![seq],
        )
        .unwrap();
    }

    let q = query(
        Some("Fix the tie-break by request latency in the leaderboard ranking"),
        &["src/benchmarks/leaderboard.rs"],
        ContextBudget::Standard,
    );
    let ctx = retrieve_context(&conn, &q).expect("retrieve");
    assert!(
        !ctx.fallback_used,
        "focused leaderboard task must stay task-aware"
    );
    assert!(
        ctx.items
            .iter()
            .any(|i| i.kind == "environment_prerequisite" && i.content.contains("vcvars64.bat")),
        "environment prerequisite missing from task-aware retrieval"
    );
    assert!(
        ctx.items
            .iter()
            .any(|i| i.kind == "verified_command" && i.content.contains("cargo test --release")),
        "verified command missing from task-aware retrieval"
    );

    let handoff = assemble_task_handoff(&conn, &q).expect("assemble");
    assert!(!handoff.fallback_used);
    assert!(
        handoff.markdown.contains("vcvars64.bat"),
        "vcvars64.bat dropped from task-aware Standard handoff"
    );
    assert!(
        handoff.markdown.contains("## Verification commands"),
        "verification commands section missing from task-aware Standard handoff"
    );
    assert!(
        handoff.markdown.contains("cargo test --release"),
        "verified command dropped from task-aware Standard handoff"
    );
}

#[test]
fn probe_prompts_are_not_treated_as_user_constraints() {
    let conn = seeded_db();
    conn.execute(
        "INSERT INTO sessions (id, source_name, project_id, title, started_at)
         VALUES ('a:probe-1', 'claude_code', 1, 'Probe', '2026-12-17T12:00:00Z')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO events (session_id, seq, timestamp, role, event_type, content)
         VALUES ('a:probe-1', 1, '2026-12-17T12:00:00Z', 'user', 'message', ?1)",
        params!["\" Reply with exactly OK and do not edit any files.`"],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO events (session_id, seq, timestamp, role, event_type, content)
         VALUES ('a:probe-1', 2, '2026-12-17T12:00:05Z', 'user', 'message', ?1)",
        params!["are there any bugs in implemented stack of software. do not commit anything just analyze"],
    )
    .unwrap();

    let ctx = retrieve_context(
        &conn,
        &query(
            Some("Fix the tie-break by request latency in the leaderboard ranking"),
            &["src/benchmarks/leaderboard.rs"],
            ContextBudget::Detailed,
        ),
    )
    .expect("retrieve");
    assert!(!ctx.fallback_used);
    for item in &ctx.items {
        let lower = item.content.to_ascii_lowercase();
        if item.kind == "constraint" || item.kind == "environment_prerequisite" {
            assert!(
                !lower.contains("reply with exactly ok"),
                "probe prompt leaked as authoritative {}: {}",
                item.kind,
                item.content
            );
            assert!(
                !lower.contains("are there any bugs"),
                "probe prompt leaked as authoritative {}: {}",
                item.kind,
                item.content
            );
            assert!(
                !lower.contains("do not edit any files"),
                "probe prompt consumed a constraint slot: {}",
                item.content
            );
        }
    }
    // Real user constraints still surface.
    assert!(ctx.items.iter().any(|i| i.kind == "constraint"
        && i.content
            .to_ascii_lowercase()
            .contains("do not introduce a vector database")));
}

#[test]
fn task_aware_mode_preserves_project_intel_environment_prerequisite() {
    let conn = seeded_db();
    let q = query(
        Some("Tighten the CSS layout overflow for the dashboard panels"),
        &["ui/styles.css"],
        ContextBudget::Standard,
    );
    let ctx = retrieve_context(&conn, &q).expect("retrieve");
    assert!(!ctx.fallback_used, "focused CSS task must stay task-aware");
    let env = ctx
        .items
        .iter()
        .find(|i| i.kind == "environment_prerequisite")
        .expect("environment prerequisite missing in task-aware mode");
    assert!(env.authoritative);
    assert!(env.content.contains("vcvars64.bat"));
    assert_eq!(env.outcome.as_deref(), Some("confirmed_success"));

    let handoff = assemble_task_handoff(&conn, &q).expect("assemble");
    assert!(!handoff.fallback_used);
    assert!(handoff.markdown.contains("vcvars64.bat"));
    assert!(handoff.markdown.contains("## Verification commands"));
}
