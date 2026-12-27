use super::apply::{
    apply_artifact, merge_preserving_existing, prepare_target_for_generation, revert_artifact,
    unified_diff, validate_relative_target_path, ApplyError, OPTIMIZER_BLOCK_END,
    OPTIMIZER_BLOCK_START,
};
use super::context::{analyze_project, select_project_evidence};
use super::generator::{
    generate_artifact, generate_artifact_with_backend, ArtifactRecord, GenerateArtifactRequest,
};
use super::{resolve_project, ArtifactType, TokenBudget, OPTIMIZER_PROMPT_VERSION};
use crate::inference::{
    BoxFuture, CancellationToken, CompletionRequest, CompletionResponse, FireworksClient,
    InferenceConfig, SemanticBackend, TokenUsage,
};
use anyhow::Result;
use rusqlite::{params, Connection};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

const MIGRATION_001: &str = include_str!("../../migrations/001_initial.sql");
const MIGRATION_004: &str = include_str!("../../migrations/004_telemetry_integrity.sql");
const MIGRATION_006: &str = include_str!("../../migrations/006_optimizer_artifacts.sql");

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(tag: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "palinex_optimizer_{}_{}_{}",
            tag,
            std::process::id(),
            nonce
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self { path }
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn test_conn() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(MIGRATION_001).unwrap();
    conn.execute_batch(MIGRATION_004).unwrap();
    conn.execute_batch(MIGRATION_006).unwrap();
    conn
}

#[allow(clippy::too_many_arguments)]
fn insert_event(
    conn: &Connection,
    session_id: &str,
    seq: i64,
    timestamp: &str,
    role: &str,
    event_type: &str,
    content: &str,
    tool_name: Option<&str>,
    is_error: i64,
) -> i64 {
    conn.execute(
        "INSERT INTO events
            (session_id, seq, timestamp, role, event_type, model, content, tool_name, is_error)
         VALUES (?1,?2,?3,?4,?5,'synthetic-model',?6,?7,?8)",
        params![session_id, seq, timestamp, role, event_type, content, tool_name, is_error],
    )
    .unwrap();
    conn.last_insert_rowid()
}

fn insert_meta(
    conn: &Connection,
    event_id: i64,
    session_id: &str,
    provenance: &str,
    intent: &str,
    is_duplicate: i64,
) {
    conn.execute(
        "INSERT INTO event_metadata
            (event_id, session_id, provenance, interaction_intent, is_duplicate,
             classification_version, updated_at)
         VALUES (?1,?2,?3,?4,?5,'1','2026-01-01T00:00:00Z')",
        params![event_id, session_id, provenance, intent, is_duplicate],
    )
    .unwrap();
}

fn seed_project(conn: &Connection, root: &Path) -> i64 {
    std::fs::write(
        root.join("Cargo.toml"),
        "[package]\nname = \"synthetic_optimizer\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO projects
            (id, name, root_path, git_remote, primary_language, manifests_json,
             has_agents_md, has_claude_md, created_at, updated_at)
         VALUES (1, 'Synthetic Optimizer Repo', ?1, 'https://example.test/synthetic/repo.git',
                 'Rust', '[\"Cargo.toml\"]', 0, 0, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        params![root.to_string_lossy().to_string()],
    )
    .unwrap();
    for (id, source, title, started, ended, errors) in [
        (
            "sess-1",
            "claude_code",
            "Synthetic task one",
            "2026-01-01T10:00:00Z",
            "2026-01-01T10:05:00Z",
            1_i64,
        ),
        (
            "sess-2",
            "codex_cli",
            "Synthetic task two",
            "2026-01-02T10:00:00Z",
            "2026-01-02T10:05:00Z",
            2_i64,
        ),
    ] {
        conn.execute(
            "INSERT INTO sessions
                (id, source_name, project_id, title, started_at, ended_at, error_signals)
             VALUES (?1,?2,1,?3,?4,?5,?6)",
            params![id, source, title, started, ended, errors],
        )
        .unwrap();
    }

    let correction = insert_event(
        conn,
        "sess-1",
        1,
        "2026-01-01T10:00:01Z",
        "user",
        "message",
        "Please use cargo test before committing. Contact dev@example.com and see https://internal.example.test/build sk-1234567890abcdefghij",
        None,
        0,
    );
    insert_meta(conn, correction, "sess-1", "human", "correction", 0);

    insert_event(
        conn,
        "sess-1",
        2,
        "2026-01-01T10:00:02Z",
        "assistant",
        "tool_use",
        r#"{"file_path":"src/lib.rs"}"#,
        Some("Read"),
        0,
    );
    insert_event(
        conn,
        "sess-1",
        3,
        "2026-01-01T10:00:03Z",
        "assistant",
        "tool_use",
        r#"{"file_path":"src/lib.rs"}"#,
        Some("Read"),
        0,
    );
    insert_event(
        conn,
        "sess-2",
        1,
        "2026-01-02T10:00:01Z",
        "assistant",
        "tool_use",
        r#"{"file_path":"src/lib.rs"}"#,
        Some("Read"),
        0,
    );
    insert_event(
        conn,
        "sess-1",
        4,
        "2026-01-01T10:00:04Z",
        "assistant",
        "tool_use",
        r#"{"command":"cargo test --all"}"#,
        Some("Bash"),
        0,
    );
    insert_event(
        conn,
        "sess-2",
        2,
        "2026-01-02T10:00:02Z",
        "assistant",
        "tool_use",
        r#"{"command":"cargo   test --all"}"#,
        Some("Bash"),
        0,
    );
    insert_event(
        conn,
        "sess-1",
        5,
        "2026-01-01T10:00:05Z",
        "tool",
        "tool_result",
        "error: could not compile `synthetic_optimizer`",
        Some("Bash"),
        1,
    );
    insert_event(
        conn,
        "sess-2",
        3,
        "2026-01-02T10:00:03Z",
        "tool",
        "tool_result",
        "test failed: assertion failed at src/lib.rs:10",
        Some("Bash"),
        1,
    );
    insert_event(
        conn,
        "sess-2",
        4,
        "2026-01-02T10:00:04Z",
        "tool",
        "tool_result",
        "test failed: assertion failed at src/lib.rs:20",
        Some("Bash"),
        1,
    );
    let interruption = insert_event(
        conn,
        "sess-2",
        5,
        "2026-01-02T10:00:05Z",
        "user",
        "message",
        "[Request interrupted by user]",
        None,
        0,
    );
    insert_meta(
        conn,
        interruption,
        "sess-2",
        "control_message",
        "interruption",
        0,
    );
    insert_event(
        conn,
        "sess-1",
        6,
        "2026-01-01T10:00:06Z",
        "assistant",
        "tool_use",
        r#"{"file_path":"README.md"}"#,
        Some("Read"),
        0,
    );
    insert_event(
        conn,
        "sess-1",
        7,
        "2026-01-01T10:00:07Z",
        "assistant",
        "message",
        "Done.",
        None,
        0,
    );
    1
}

#[test]
fn evidence_selection_and_context_recommendations_are_exact() {
    let repo = TempDir::new("evidence");
    let conn = test_conn();
    seed_project(&conn, &repo.path);
    let project = resolve_project(&conn, 1).unwrap();
    let bundle = select_project_evidence(&conn, &project).unwrap();
    let c = &bundle.counts;
    assert_eq!(c.sessions_scoped, 2);
    assert_eq!(c.events_scanned, 12);
    assert_eq!(c.files_read_total, 4);
    assert_eq!(c.repeated_read_files, 1);
    assert_eq!(c.repeated_read_events, 3);
    assert_eq!(c.error_events_total, 3);
    assert_eq!(c.recurring_error_patterns, 1);
    assert_eq!(c.recurring_error_events, 2);
    assert_eq!(c.repeated_commands, 1);
    assert_eq!(c.repeated_command_events, 2);
    assert_eq!(c.human_corrections, 1);
    assert_eq!(c.interrupted_sessions, 1);
    assert_eq!(c.manifests, 1);
    assert!(bundle
        .items
        .iter()
        .any(|i| i.kind == "repeated_file_read" && i.count == 3));
    assert!(bundle
        .items
        .iter()
        .any(|i| i.kind == "human_correction" && i.event_ids.len() == 1));
    assert!(bundle
        .items
        .iter()
        .any(|i| i.kind == "interrupted_session" && i.session_ids == vec!["sess-2"]));

    let analysis = analyze_project(&conn, 1).unwrap();
    assert_eq!(analysis.counts, *c);
    assert!(!analysis.recommendations.is_empty());
    let types: Vec<&str> = analysis
        .recommendations
        .iter()
        .map(|r| r.artifact_type.as_str())
        .collect();
    assert!(types.contains(&"agents_md"));
    assert!(types.contains(&"repo_map"));
    assert!(types.contains(&"troubleshooting_md"));
    assert!(types.contains(&"handoff_md"));
    for (idx, rec) in analysis.recommendations.iter().enumerate() {
        assert_eq!(rec.rank, idx + 1);
        assert_eq!(rec.evidence_counts, *c);
        assert!(rec.estimated_token_overhead > 0);
        assert!(!rec.reason.is_empty());
        assert!(!rec.evidence_refs.is_empty());
    }
    let ranks: Vec<i64> = analysis.recommendations.iter().map(|r| r.score).collect();
    assert!(ranks.windows(2).all(|w| w[0] >= w[1]));
    let analysis_json = serde_json::to_string(&analysis).unwrap();
    assert!(!analysis_json.contains("dev@example.com"));
    assert!(!analysis_json.contains("sk-1234567890abcdefghij"));
}

struct ArtifactMockBackend {
    calls: AtomicUsize,
    requests: Mutex<Vec<CompletionRequest>>,
    large_text: bool,
}

impl ArtifactMockBackend {
    fn new(large_text: bool) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
            large_text,
        }
    }
}

impl SemanticBackend for ArtifactMockBackend {
    fn backend_name(&self) -> &'static str {
        "artifact-mock"
    }

    fn complete<'a>(
        &'a self,
        request: CompletionRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<CompletionResponse>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.requests.lock().unwrap().push(request.clone());
            if cancel.is_cancelled() {
                return Err(anyhow::anyhow!("cancelled"));
            }
            let user = request
                .messages
                .iter()
                .find(|m| m.role == "user")
                .map(|m| m.content.clone())
                .unwrap_or_default();
            let start = user.find('{').unwrap_or(0);
            let payload: serde_json::Value =
                serde_json::from_str(&user[start..]).unwrap_or_else(|_| json!({}));
            let first_id = payload
                .get("allowed_evidence_ids")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|v| v.as_str())
                .unwrap_or("E1")
                .to_string();
            let text = if self.large_text {
                "Repeated instruction ".repeat(80)
            } else {
                "Follow the evidence-backed project rule.".to_string()
            };
            let body = if self.large_text {
                "Section detail ".repeat(100)
            } else {
                "Mock section body.".to_string()
            };
            let summary = if self.large_text {
                "Summary ".repeat(120)
            } else {
                "Mock artifact summary.".to_string()
            };
            let sections: Vec<serde_json::Value> = (0..6)
                .map(|i| {
                    json!({
                        "heading": format!("Section {i}"),
                        "body": body,
                        "evidence_ids": [first_id]
                    })
                })
                .collect();
            let draft = json!({
                "title": "Mock Artifact",
                "summary": summary,
                "instructions": [
                    {"text": text, "evidence_ids": [first_id]}
                ],
                "sections": sections
            });
            let content = serde_json::to_string(&draft)?;
            let prompt_tokens = request
                .messages
                .iter()
                .map(|m| (m.content.chars().count() as u64).div_ceil(4))
                .sum::<u64>();
            let completion_tokens = (content.chars().count() as u64).div_ceil(4);
            Ok(CompletionResponse {
                content,
                usage: TokenUsage {
                    prompt_tokens,
                    completion_tokens,
                    total_tokens: prompt_tokens + completion_tokens,
                    estimated: true,
                },
                finish_reason: Some("stop".to_string()),
                model: request.model,
                latency_ms: 1,
                cost_usd: None,
            })
        })
    }
}

#[tokio::test]
async fn redaction_runs_before_external_generation() {
    let repo = TempDir::new("redaction");
    let conn = Arc::new(Mutex::new(test_conn()));
    {
        let guard = conn.lock().unwrap();
        seed_project(&guard, &repo.path);
    }
    let backend = Arc::new(ArtifactMockBackend::new(false));
    let config = InferenceConfig {
        model: Some("mock-optimizer-model".to_string()),
        allow_high_risk_submission: true,
        ..Default::default()
    };
    let req = GenerateArtifactRequest {
        project_id: 1,
        artifact_type: ArtifactType::AgentsMd,
        token_budget: TokenBudget::Standard,
        target_path: None,
        dry_run: false,
    };
    let record = generate_artifact_with_backend(
        conn.clone(),
        Some(backend.clone()),
        &config,
        req,
        "test-backend",
        None,
    )
    .await
    .unwrap();
    assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
    let requests = backend.requests.lock().unwrap();
    let all_text = requests[0]
        .messages
        .iter()
        .map(|m| m.content.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for raw in [
        "dev@example.com",
        "sk-1234567890abcdefghij",
        "https://internal.example.test/build",
    ] {
        assert!(!all_text.contains(raw), "raw sensitive value leaked: {raw}");
    }
    assert!(all_text.contains("[REDACTED_"));
    assert!(!record.evidence_json.contains("dev@example.com"));
    assert!(!record.evidence_json.contains("sk-1234567890abcdefghij"));
    assert!(record.evidence_document.redaction.total_replacements > 0);
    assert_eq!(record.evidence_document.generation.mode, "model");
    assert_eq!(record.status, "draft");
}

#[tokio::test]
async fn token_budget_is_enforced_for_prompt_and_output() {
    let repo = TempDir::new("budget");
    let conn = Arc::new(Mutex::new(test_conn()));
    {
        let guard = conn.lock().unwrap();
        seed_project(&guard, &repo.path);
    }
    for budget in [
        TokenBudget::Compact,
        TokenBudget::Standard,
        TokenBudget::Detailed,
    ] {
        let backend = Arc::new(ArtifactMockBackend::new(true));
        let config = InferenceConfig {
            model: Some("mock-optimizer-model".to_string()),
            allow_high_risk_submission: true,
            ..Default::default()
        };
        let req = GenerateArtifactRequest {
            project_id: 1,
            artifact_type: ArtifactType::AgentsMd,
            token_budget: budget,
            target_path: Some(format!("budget-{}.md", budget.as_str())),
            dry_run: false,
        };
        let record = generate_artifact_with_backend(
            conn.clone(),
            Some(backend.clone()),
            &config,
            req,
            "test-backend",
            None,
        )
        .await
        .unwrap();
        assert!(
            record.token_estimate <= budget.max_tokens() as i64,
            "budget {:?} token estimate {} exceeds {}",
            budget,
            record.token_estimate,
            budget.max_tokens()
        );
        assert!(record.content.chars().count() <= budget.max_chars() + 20);
        let requests = backend.requests.lock().unwrap();
        let user_chars = requests[0]
            .messages
            .iter()
            .find(|m| m.role == "user")
            .map(|m| m.content.chars().count())
            .unwrap_or(0);
        assert!(
            user_chars <= budget.max_chars(),
            "user prompt {} chars exceeds budget chars {}",
            user_chars,
            budget.max_chars()
        );
        assert_eq!(
            record.evidence_document.generation.token_budget,
            budget.as_str()
        );
    }
}

#[tokio::test]
async fn fallback_without_fireworks_key_is_deterministic_and_cached() {
    let repo = TempDir::new("fallback");
    let conn = Arc::new(Mutex::new(test_conn()));
    {
        let guard = conn.lock().unwrap();
        seed_project(&guard, &repo.path);
    }
    let fireworks = FireworksClient::from_config(
        None,
        "http://127.0.0.1:1".to_string(),
        InferenceConfig {
            allow_high_risk_submission: true,
            ..Default::default()
        },
    );
    let req = GenerateArtifactRequest {
        project_id: 1,
        artifact_type: ArtifactType::TroubleshootingMd,
        token_budget: TokenBudget::Standard,
        target_path: None,
        dry_run: false,
    };
    let first = generate_artifact(conn.clone(), &fireworks, req.clone())
        .await
        .unwrap();
    assert_eq!(first.evidence_document.generation.mode, "fallback");
    assert_eq_reason(&first, "fireworks_api_key_not_configured");
    assert!(first.content.contains("[evidence: E"));
    assert_eq!(first.status, "draft");
    let second = generate_artifact(conn.clone(), &fireworks, req)
        .await
        .unwrap();
    assert!(second.evidence_document.generation.cache_hit);
    assert_eq!(first.content, second.content);
    let cache_rows: i64 = conn
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM analysis_cache", [], |r| r.get(0))
        .unwrap();
    assert_eq!(cache_rows, 1);
}

fn assert_eq_reason(record: &ArtifactRecord, expected: &str) {
    assert_eq!(
        record
            .evidence_document
            .generation
            .fallback_reason
            .as_deref(),
        Some(expected)
    );
}

#[tokio::test]
async fn model_generation_is_cached_in_analysis_cache() {
    let repo = TempDir::new("cache");
    let conn = Arc::new(Mutex::new(test_conn()));
    {
        let guard = conn.lock().unwrap();
        seed_project(&guard, &repo.path);
    }
    let backend = Arc::new(ArtifactMockBackend::new(false));
    let config = InferenceConfig {
        model: Some("mock-optimizer-model".to_string()),
        allow_high_risk_submission: true,
        ..Default::default()
    };
    let req = GenerateArtifactRequest {
        project_id: 1,
        artifact_type: ArtifactType::RepoMap,
        token_budget: TokenBudget::Compact,
        target_path: None,
        dry_run: false,
    };
    let first = generate_artifact_with_backend(
        conn.clone(),
        Some(backend.clone()),
        &config,
        req.clone(),
        "test-backend",
        None,
    )
    .await
    .unwrap();
    assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
    assert!(!first.evidence_document.generation.cache_hit);
    let second = generate_artifact_with_backend(
        conn.clone(),
        Some(backend.clone()),
        &config,
        req,
        "test-backend",
        None,
    )
    .await
    .unwrap();
    assert_eq!(backend.calls.load(Ordering::SeqCst), 1);
    assert!(second.evidence_document.generation.cache_hit);
    assert_eq!(second.content, first.content);
    let cache_rows: i64 = conn
        .lock()
        .unwrap()
        .query_row("SELECT COUNT(*) FROM analysis_cache", [], |r| r.get(0))
        .unwrap();
    assert_eq!(cache_rows, 1);
}

#[test]
fn diff_generation_preserves_existing_sections() {
    let existing = "# Existing\n\nKeep this section.\n";
    let generated = "# Generated\n\nUse cargo test.\n";
    let merged = merge_preserving_existing(Some(existing), generated);
    assert!(merged.contains("Keep this section."));
    assert!(merged.contains(OPTIMIZER_BLOCK_START));
    assert!(merged.contains(generated.trim()));

    let replaced = merge_preserving_existing(Some(&merged), "# Generated v2\n\nRule v2.\n");
    assert!(replaced.contains("Keep this section."));
    assert!(replaced.contains("# Generated v2"));
    assert!(!replaced.contains("# Generated\n"));
    assert_eq!(
        replaced.matches(OPTIMIZER_BLOCK_START).count(),
        1,
        "marker block should be replaced, not duplicated"
    );
    assert_eq!(replaced.matches(OPTIMIZER_BLOCK_END).count(), 1);

    let diff = unified_diff(Some(existing), &merged, "AGENTS.md");
    assert!(diff.contains("--- a/AGENTS.md"));
    assert!(diff.contains("+++ b/AGENTS.md"));
    assert!(diff.contains("@@ -"));
    assert!(diff.contains("+<!-- palinex:optimizer:start -->"));
    let new_file_diff = unified_diff(None, "hello\nworld\n", "NEW.md");
    assert!(new_file_diff.contains("--- /dev/null"));
    assert!(new_file_diff.contains("@@ -0,0 +1,2 @@"));
    assert!(unified_diff(Some("same\n"), "same\n", "SAME.md").is_empty());
}

#[test]
fn path_traversal_is_rejected() {
    for bad in [
        "../escape.md",
        "nested/../../escape.md",
        "/etc/passwd",
        "\\windows\\system32\\file",
        "C:\\temp\\escape.md",
        "C:/temp/escape.md",
        "dir/./file.md",
        "dir//file.md",
        "",
    ] {
        assert!(
            validate_relative_target_path(bad).is_err(),
            "path should be rejected: {bad}"
        );
    }
    assert!(validate_relative_target_path("docs/AGENTS.md").is_ok());

    let repo = TempDir::new("traversal");
    let conn = test_conn();
    seed_project(&conn, &repo.path);
    assert!(matches!(
        prepare_target_for_generation(&repo.path.to_string_lossy(), "../escape.md", "generated"),
        Err(ApplyError::InvalidPath(_))
    ));
    conn.execute(
        "INSERT INTO generated_artifacts
            (project_id, artifact_type, target_path, title, content, previous_content,
             diff_text, token_estimate, evidence_json, status, created_at, applied_at)
         VALUES (1, 'agents_md', '../escape.md', 'Bad', 'evil', NULL, '', 1, '{}', 'draft',
                 '2026-01-01T00:00:00Z', NULL)",
        [],
    )
    .unwrap();
    let artifact_id = conn.last_insert_rowid();
    assert!(matches!(
        apply_artifact(&conn, artifact_id),
        Err(ApplyError::InvalidPath(_))
    ));
    assert!(!repo.path.parent().unwrap().join("escape.md").exists());
}

#[tokio::test]
async fn apply_and_revert_restore_target_file() {
    let repo = TempDir::new("apply");
    let original = "# Existing\n\nKeep this section.\n";
    std::fs::write(repo.path.join("AGENTS.md"), original).unwrap();
    let conn = Arc::new(Mutex::new(test_conn()));
    {
        let guard = conn.lock().unwrap();
        seed_project(&guard, &repo.path);
    }
    let fireworks = FireworksClient::from_config(
        None,
        "http://127.0.0.1:1".to_string(),
        InferenceConfig::default(),
    );
    let record = generate_artifact(
        conn.clone(),
        &fireworks,
        GenerateArtifactRequest {
            project_id: 1,
            artifact_type: ArtifactType::AgentsMd,
            token_budget: TokenBudget::Standard,
            target_path: None,
            dry_run: false,
        },
    )
    .await
    .unwrap();
    assert_eq!(record.previous_content.as_deref(), Some(original));
    assert!(record.diff_text.contains("--- a/AGENTS.md"));
    assert!(record.content.contains("Keep this section."));

    {
        let guard = conn.lock().unwrap();
        apply_artifact(&guard, record.id).unwrap();
        let status: String = guard
            .query_row(
                "SELECT status FROM generated_artifacts WHERE id = ?1",
                params![record.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, "applied");
    }
    let applied = std::fs::read_to_string(repo.path.join("AGENTS.md")).unwrap();
    assert!(applied.contains("Keep this section."));
    assert!(applied.contains(OPTIMIZER_BLOCK_START));
    assert!(applied.contains(OPTIMIZER_BLOCK_END));

    {
        let guard = conn.lock().unwrap();
        revert_artifact(&guard, record.id).unwrap();
        let status: String = guard
            .query_row(
                "SELECT status FROM generated_artifacts WHERE id = ?1",
                params![record.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(status, "reverted");
    }
    let reverted = std::fs::read_to_string(repo.path.join("AGENTS.md")).unwrap();
    assert_eq!(reverted, original);
}

#[tokio::test]
async fn apply_and_revert_detect_file_conflicts() {
    let repo = TempDir::new("conflict");
    let original = "# Existing\n";
    std::fs::write(repo.path.join("TROUBLESHOOTING.md"), original).unwrap();
    let conn = Arc::new(Mutex::new(test_conn()));
    {
        let guard = conn.lock().unwrap();
        seed_project(&guard, &repo.path);
    }
    let fireworks = FireworksClient::from_config(
        None,
        "http://127.0.0.1:1".to_string(),
        InferenceConfig::default(),
    );
    let record = generate_artifact(
        conn.clone(),
        &fireworks,
        GenerateArtifactRequest {
            project_id: 1,
            artifact_type: ArtifactType::TroubleshootingMd,
            token_budget: TokenBudget::Standard,
            target_path: None,
            dry_run: false,
        },
    )
    .await
    .unwrap();
    std::fs::write(repo.path.join("TROUBLESHOOTING.md"), "# User edit\n").unwrap();
    {
        let guard = conn.lock().unwrap();
        assert!(matches!(
            apply_artifact(&guard, record.id),
            Err(ApplyError::Conflict(_))
        ));
    }

    // Revert the user edit, apply cleanly, then modify the file before revert.
    std::fs::write(repo.path.join("TROUBLESHOOTING.md"), original).unwrap();
    {
        let guard = conn.lock().unwrap();
        apply_artifact(&guard, record.id).unwrap();
    }
    std::fs::write(
        repo.path.join("TROUBLESHOOTING.md"),
        "# Edited after apply\n",
    )
    .unwrap();
    {
        let guard = conn.lock().unwrap();
        assert!(matches!(
            revert_artifact(&guard, record.id),
            Err(ApplyError::Conflict(_))
        ));
    }
}

#[test]
fn migration_006_is_idempotent_and_preserves_data() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(MIGRATION_001).unwrap();
    conn.execute_batch(MIGRATION_004).unwrap();
    conn.execute_batch(MIGRATION_006).unwrap();
    conn.execute_batch(MIGRATION_006).unwrap();
    let artifact_cols = crate::adapters::table_columns(&conn, "generated_artifacts").unwrap();
    for col in [
        "id",
        "project_id",
        "artifact_type",
        "target_path",
        "title",
        "content",
        "previous_content",
        "diff_text",
        "token_estimate",
        "evidence_json",
        "status",
        "created_at",
        "applied_at",
    ] {
        assert!(artifact_cols.iter().any(|c| c == col), "missing {col}");
    }
    let link_cols = crate::adapters::table_columns(&conn, "artifact_evidence_links").unwrap();
    for col in [
        "artifact_id",
        "project_id",
        "session_id",
        "event_id",
        "evidence_kind",
        "created_at",
    ] {
        assert!(link_cols.iter().any(|c| c == col), "missing link {col}");
    }
    conn.execute(
        "INSERT INTO projects (name, root_path, created_at, updated_at)
         VALUES ('Synthetic', '/tmp/synthetic', '2026-01-01', '2026-01-01')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO generated_artifacts
            (project_id, artifact_type, target_path, title, content, diff_text,
             token_estimate, evidence_json, status, created_at)
         VALUES (1, 'agents_md', 'AGENTS.md', 'AGENTS.md', 'content', '', 1, '{}', 'draft',
                 '2026-01-01T00:00:00Z')",
        [],
    )
    .unwrap();
    let artifact_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO artifact_evidence_links
            (artifact_id, project_id, session_id, event_id, evidence_kind, evidence_id, created_at)
         VALUES (?1, 1, 'sess-1', 1, 'human_correction', 'E1', '2026-01-01T00:00:00Z')",
        params![artifact_id],
    )
    .unwrap();
    conn.execute_batch(MIGRATION_006).unwrap();
    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM generated_artifacts", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 1);
    let links: i64 = conn
        .query_row("SELECT COUNT(*) FROM artifact_evidence_links", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(links, 1);
    assert_eq!(OPTIMIZER_PROMPT_VERSION, "optimizer_artifact_v1");
}

// Small compile-time guard that helper imports stay referenced in test builds.
#[allow(dead_code)]
fn _unused_prompt_version_guard() -> &'static str {
    OPTIMIZER_PROMPT_VERSION
}
