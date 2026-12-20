use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use super::readiness::{
    detect_language, evaluate_with_probe_cache, parse_project_manifests, ChecklistSubject,
    StartingCommitCache,
};
use super::{
    add_summary_counts, checklist_from_json, normalize_origin, now_rfc3339, origin_description,
    origin_label, readiness_from_json, summarize_checklist, CandidateCommit, ChecklistItem,
    EnvironmentDetail, EnvironmentRecord, EnvironmentSummary, ReadinessSummary, ORIGIN_DERIVED,
    ORIGIN_RECONSTRUCTED,
};

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CandidateSpec {
    pub objective: Option<String>,
    pub session_title: Option<String>,
    pub source_name: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub test_commands: Vec<String>,
    pub test_runs: i64,
    pub test_failures: i64,
    pub fail_to_pass: i64,
    pub edit_count: i64,
    pub edited_files: Vec<String>,
    pub suggested_base_commit: Option<String>,
    pub project_name: Option<String>,
    pub project_root: Option<String>,
    pub git_remote: Option<String>,
    pub manifests: Vec<String>,
    pub score: i64,
    pub ranking_reasons: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentCandidate {
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<i64>,
    pub name: String,
    pub origin: String,
    pub origin_label: String,
    pub origin_description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify_cmd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    pub checklist: Vec<ChecklistItem>,
    pub readiness: ReadinessSummary,
    #[serde(flatten)]
    pub spec: CandidateSpec,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveryResponse {
    pub summary: EnvironmentSummary,
    pub candidates: Vec<EnvironmentCandidate>,
    pub upserted: i64,
    pub generated_at: String,
}

#[derive(Debug, Clone)]
struct ProjectInfo {
    name: String,
    root_path: String,
    git_remote: Option<String>,
    primary_language: Option<String>,
    manifests: Vec<String>,
}

#[derive(Debug, Clone)]
struct SessionMeta {
    id: String,
    source_name: String,
    project_raw: Option<i64>,
    project_canonical: Option<i64>,
    title: Option<String>,
    cwd: Option<String>,
    started_at: Option<String>,
    ended_at: Option<String>,
}

#[derive(Debug, Default)]
struct SessionActivity {
    objective: Option<String>,
    objective_score: Option<i64>,
    test_commands: Vec<String>,
    test_command_counts: BTreeMap<String, (String, i64)>,
    test_runs: i64,
    test_failures: i64,
    fail_to_pass: i64,
    edit_count: i64,
    edited_files: Vec<String>,
    last_test_failed: HashMap<String, bool>,
}

fn parse_json(content: &str) -> Option<serde_json::Value> {
    serde_json::from_str::<serde_json::Value>(content.trim()).ok()
}

fn value_string(value: &serde_json::Value, keys: &[&str]) -> Option<String> {
    if let Some(obj) = value.as_object() {
        for key in keys {
            if let Some(s) = obj.get(*key).and_then(|v| v.as_str()) {
                if !s.trim().is_empty() {
                    return Some(s.trim().to_string());
                }
            }
        }
        for nested_key in ["args", "arguments", "input", "parameters", "tool_input"] {
            if let Some(nested) = obj.get(nested_key) {
                if let Some(s) = value_string(nested, keys) {
                    return Some(s);
                }
            }
        }
    }
    None
}

fn extract_path(value: &serde_json::Value) -> Option<String> {
    value_string(
        value,
        &[
            "file_path",
            "filePath",
            "path",
            "file",
            "target_file",
            "targetFile",
            "filename",
            "target",
            "filepath",
        ],
    )
}

fn extract_command(value: &serde_json::Value) -> Option<String> {
    value_string(
        value,
        &[
            "command",
            "cmd",
            "script",
            "command_line",
            "commandLine",
            "shell_command",
        ],
    )
}

fn is_edit_tool(tool: &str) -> bool {
    let t = tool.to_lowercase();
    t.contains("edit")
        || t.contains("write")
        || t.contains("patch")
        || t.contains("replace")
        || t.contains("create_file")
        || t.contains("delete_file")
        || t.contains("str_replace")
        || t.contains("multiedit")
}

fn is_shell_tool(tool: &str) -> bool {
    let t = tool.to_lowercase();
    t.contains("bash")
        || t.contains("shell")
        || t.contains("exec")
        || t.contains("command")
        || t.contains("terminal")
        || t.contains("powershell")
        || t == "run"
        || t.contains("run_command")
}

fn normalize_command(cmd: &str) -> String {
    cmd.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn display_command(cmd: &str) -> String {
    let collapsed = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > 180 {
        collapsed.chars().take(177).collect::<String>() + "…"
    } else {
        collapsed
    }
}

fn strip_shell_redirect_tail(segment: &str) -> &str {
    let bytes = segment.as_bytes();
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && quote == Some(b'"') {
            escaped = true;
            i += 1;
            continue;
        }
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
            i += 1;
            continue;
        }
        if b == b'\'' || b == b'"' {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'|' || b == b'>' || b == b'<' {
            let mut cut = i;
            if (b == b'>' || b == b'<')
                && i > 0
                && matches!(bytes[i - 1], b'0' | b'1' | b'2' | b'*')
            {
                let before = i - 1;
                if before == 0 || bytes[before - 1].is_ascii_whitespace() {
                    cut = before;
                }
            }
            return segment[..cut].trim_end();
        }
        i += 1;
    }
    segment.trim()
}

fn is_env_assignment_token(token: &str) -> bool {
    let Some((key, _value)) = token.split_once('=') else {
        return false;
    };
    let key = key.strip_prefix("$env:").unwrap_or(key);
    if key.is_empty() || key.starts_with('-') || key.contains('/') || key.contains('\\') {
        return false;
    }
    key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn strip_leading_shell_wrappers(mut segment: &str) -> &str {
    loop {
        let trimmed = segment.trim_start();
        if trimmed.is_empty() {
            return trimmed;
        }
        let mut parts = trimmed.splitn(2, char::is_whitespace);
        let first = parts.next().unwrap_or("");
        let rest = parts.next().unwrap_or("").trim_start();
        let first_lower = first.to_ascii_lowercase();
        if first_lower == "time" {
            if rest.is_empty() {
                return "";
            }
            segment = rest;
            continue;
        }
        if first_lower == "timeout" {
            if rest.is_empty() {
                return "";
            }
            let mut duration_parts = rest.splitn(2, char::is_whitespace);
            let _duration = duration_parts.next().unwrap_or("");
            let after = duration_parts.next().unwrap_or("").trim_start();
            if after.is_empty() {
                return "";
            }
            segment = after;
            continue;
        }
        if is_env_assignment_token(first) {
            if rest.is_empty() {
                return "";
            }
            segment = rest;
            continue;
        }
        return trimmed;
    }
}

fn has_unclosed_subshell(segment: &str) -> bool {
    let bytes = segment.as_bytes();
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let mut depth: i32 = 0;
    let mut backticks: i32 = 0;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && quote == Some(b'"') {
            escaped = true;
            i += 1;
            continue;
        }
        if quote == Some(b'\'') {
            if b == b'\'' {
                quote = None;
            }
            i += 1;
            continue;
        }
        if quote == Some(b'"') && b == b'"' {
            quote = None;
            i += 1;
            continue;
        }
        if quote.is_none() && (b == b'\'' || b == b'"') {
            quote = Some(b);
            i += 1;
            continue;
        }
        if b == b'`' {
            backticks += 1;
            i += 1;
            continue;
        }
        if b == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'(' {
            depth += 1;
            i += 2;
            continue;
        }
        if b == b'(' && depth > 0 {
            depth += 1;
            i += 1;
            continue;
        }
        if b == b')' && depth > 0 {
            depth -= 1;
            i += 1;
            continue;
        }
        i += 1;
    }
    depth > 0 || backticks % 2 != 0
}

fn looks_like_test_invocation(seg: &str) -> bool {
    let lower = seg.trim().to_lowercase();
    if lower.is_empty()
        || lower.starts_with("cd ")
        || lower.starts_with("find ")
        || lower.starts_with("wc ")
        || lower.starts_with("echo ")
        || lower.starts_with("git ")
        || lower.starts_with("mkdir ")
        || lower.starts_with("sed ")
        || lower.starts_with("grep ")
        || lower.starts_with("cat ")
        || lower.starts_with("ls ")
        || lower.starts_with("robocopy ")
        || lower.starts_with("taskkill ")
        || lower.starts_with("ruff format")
        || lower.contains(".pytest_cache")
        || has_unclosed_subshell(&lower)
    {
        return false;
    }
    if let Some(first) = lower.split_whitespace().next() {
        if is_env_assignment_token(first) || first.starts_with("s=") {
            return false;
        }
    }
    [
        "pytest",
        "py.test",
        "cargo test",
        "cargo nextest",
        "npm test",
        "npm run test",
        "yarn test",
        "pnpm test",
        "bun test",
        "go test",
        "dotnet test",
        "mvn test",
        "mvn verify",
        "gradle test",
        "gradlew test",
        "vitest",
        "jest",
        "rspec",
        "phpunit",
        "unittest",
        "ctest",
        "make test",
        "just test",
        "playwright test",
        "cypress run",
        "tox",
        "nox",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

pub(crate) fn extract_clean_test_command(cmd: &str) -> Option<String> {
    let mut candidate: Option<String> = None;
    for part in cmd
        .split("&&")
        .flat_map(|p| p.split("||"))
        .flat_map(|p| p.split(';'))
        .flat_map(|p| p.lines())
    {
        let trimmed = part.trim();
        if trimmed.is_empty() || has_unclosed_subshell(trimmed) {
            continue;
        }
        let without_tail = strip_shell_redirect_tail(trimmed);
        let cleaned = strip_leading_shell_wrappers(without_tail).trim();
        if cleaned.is_empty() || has_unclosed_subshell(cleaned) {
            continue;
        }
        if looks_like_test_invocation(cleaned) {
            let collapsed = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
            if collapsed.chars().count() <= 180 && !collapsed.contains('\0') {
                candidate = Some(collapsed);
                break;
            }
        }
    }
    candidate
}

/// A stored verify_cmd is reusable only when it is a clean test invocation
/// that passes the same safety validation used at execution time. This keeps
/// valid custom user edits while replacing polluted commands on re-discovery.
pub(crate) fn is_clean_verify_command(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return false;
    }
    if crate::environments::executor::validate_verify_cmd(trimmed).is_err() {
        return false;
    }
    let collapsed = trimmed.split_whitespace().collect::<Vec<_>>().join(" ");
    match extract_clean_test_command(trimmed) {
        Some(clean) => clean == collapsed,
        None => false,
    }
}

fn looks_like_human_objective(content: &str) -> bool {
    let trimmed = content.trim();
    if trimmed.chars().count() < 12 {
        return false;
    }
    let lower = trimmed.to_lowercase();
    if lower.contains("<system-reminder>")
        || lower.contains("this session is being continued")
        || lower.contains("<environment_context>")
        || lower.contains("# agents.md instructions")
        || lower.contains("<instructions>")
        || lower.contains("you are an explorer")
        || lower.contains("parent conversation id")
        || lower.starts_with("<diff")
        || lower.starts_with("diff --git")
        || lower.contains("stop hook feedback")
        || lower.contains("<command-name>")
        || lower.contains("<local-command")
        || lower.contains("<artifact-content-authored-by-others")
        || lower.contains("[request interrupted by user]")
        || lower.contains("usage limit")
        || lower.contains("hit your limit")
        || lower.contains("limit reached")
        || lower == "continue"
        || lower == "continue."
        || lower == "try again"
        || lower == "retry"
        || lower.starts_with("continue from where")
        || trimmed.starts_with('<')
    {
        return false;
    }
    if lower.starts_with("continue ") && lower.len() <= 40 {
        return false;
    }
    let alnum = trimmed.chars().filter(|c| c.is_alphanumeric()).count();
    alnum >= 6
}

fn normalize_objective_phrase(text: &str) -> String {
    text.trim()
        .trim_matches(|c: char| matches!(c, '.' | '!' | '?' | ',' | ';' | ':' | '"' | '\'' | '`'))
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Reject short chat replies, confirmations, and trivial meta/probe prompts
/// so they never become the developer objective of a benchmark task.
pub fn is_substantive_objective(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.chars().count() < 24 {
        return false;
    }
    if !looks_like_human_objective(trimmed) {
        return false;
    }
    let lower = trimmed.to_lowercase();
    let normalized = normalize_objective_phrase(trimmed);
    const CONFIRMATIONS: &[&str] = &[
        "done",
        "done, push it",
        "done push it",
        "push it",
        "push",
        "looks good",
        "looks good to me",
        "ok",
        "okay",
        "yes",
        "yep",
        "yeah",
        "lgtm",
        "i'll test",
        "i'll test first",
        "i will test",
        "i will test first",
        "thanks",
        "thank you",
        "commit it",
        "commit",
        "ship it",
        "go ahead",
        "proceed",
        "sounds good",
        "do it",
        "please do it",
        "good",
        "great",
        "perfect",
        "nice",
        "continue",
        "try again",
        "retry",
        "okay thanks",
    ];
    if CONFIRMATIONS.iter().any(|phrase| normalized == *phrase) {
        return false;
    }
    for phrase in CONFIRMATIONS {
        if let Some(rest) = normalized.strip_prefix(phrase) {
            if rest.is_empty() || rest.starts_with(' ') || rest.starts_with(',') {
                let tail_words = rest.split_whitespace().count();
                if tail_words <= 2 {
                    return false;
                }
            }
        }
    }
    const TRIVIAL_PROBES: &[&str] = &[
        "reply with exactly",
        "respond with exactly",
        "answer with exactly",
        "just reply",
        "just say",
        "say ok",
        "say okay",
        "reply ok",
        "reply with ok",
        "what code is public",
        "what's public",
        "what is public",
        "what files are public",
        "list the files",
        "list files",
        "print ok",
        "output ok",
    ];
    if TRIVIAL_PROBES.iter().any(|probe| lower.contains(probe)) {
        return false;
    }
    let words: Vec<&str> = normalized.split_whitespace().collect();
    if words.len() < 4 {
        return false;
    }
    let substantive_words = words
        .iter()
        .filter(|word| {
            let cleaned =
                word.trim_matches(|c: char| !c.is_alphanumeric() && c != '\'' && c != '-');
            cleaned.len() >= 3
                && !matches!(
                    cleaned,
                    "the"
                        | "and"
                        | "for"
                        | "that"
                        | "this"
                        | "with"
                        | "please"
                        | "can"
                        | "you"
                        | "okay"
                        | "ok"
                        | "yes"
                        | "done"
                        | "just"
                        | "now"
                        | "it"
                        | "is"
                        | "are"
                        | "what"
                        | "code"
                        | "public"
                        | "test"
                        | "first"
                        | "will"
                        | "have"
                        | "looks"
                        | "good"
                        | "thanks"
                        | "push"
                        | "commit"
                        | "lgtm"
                        | "hey"
                        | "hello"
                        | "reply"
                        | "exactly"
                )
        })
        .count();
    substantive_words >= 2
}

fn objective_score(text: &str) -> i64 {
    let lower = text.to_lowercase();
    let mut score = (text.trim().chars().count() as i64).min(600);
    const ENGINEERING_KEYWORDS: &[&str] = &[
        "fix",
        "implement",
        "add",
        "update",
        "refactor",
        "debug",
        "bug",
        "error",
        "failing",
        "parser",
        "function",
        "module",
        "endpoint",
        "api",
        "test",
        "tests",
        "build",
        "create",
        "remove",
        "support",
        "ensure",
        "migration",
        "database",
        "sql",
        "component",
        "route",
        "handler",
        "import",
        "export",
        "compile",
        "lint",
        "performance",
        "regression",
        "feature",
        "issue",
        "crash",
        "panic",
        "timeout",
        "memory",
        "cache",
        "auth",
        "login",
        "validation",
        "src/",
        ".rs",
        ".py",
        ".ts",
        ".tsx",
        ".js",
        ".go",
    ];
    for keyword in ENGINEERING_KEYWORDS {
        if lower.contains(keyword) {
            score += 40;
        }
    }
    if lower.contains("please") {
        score -= 5;
    }
    if lower.contains('?') {
        score -= 10;
    }
    score
}

fn detect_language_for_candidate(
    repo_path: Option<&Path>,
    project_language: Option<&str>,
    project_manifests: &[String],
    edited_files: &[String],
    test_commands: &[String],
) -> Option<String> {
    let repo_exists = repo_path.filter(|p| p.exists());
    if let Some(repo) = repo_exists {
        if repo.join("Cargo.toml").is_file() {
            return Some("Rust".to_string());
        }
    }
    let manifest_matches = |names: &[&str]| {
        names.iter().any(|name| {
            project_manifests
                .iter()
                .any(|m| m.trim().eq_ignore_ascii_case(name))
        })
    };
    let edited_has_cargo = edited_files.iter().any(|f| {
        f.replace('\\', "/")
            .rsplit('/')
            .next()
            .map(|name| name.eq_ignore_ascii_case("Cargo.toml"))
            .unwrap_or(false)
    });
    let cargo_test_command = test_commands.iter().any(|cmd| {
        let lower = cmd.to_ascii_lowercase();
        lower.contains("cargo test") || lower.contains("cargo nextest")
    });
    if manifest_matches(&["Cargo.toml"]) || edited_has_cargo || cargo_test_command {
        return Some("Rust".to_string());
    }
    if let Some(repo) = repo_exists {
        let checks = [
            ("tsconfig.json", "TypeScript/JavaScript"),
            ("package.json", "TypeScript/JavaScript"),
            ("pyproject.toml", "Python"),
            ("requirements.txt", "Python"),
            ("setup.py", "Python"),
            ("setup.cfg", "Python"),
            ("go.mod", "Go"),
        ];
        for (file, lang) in checks {
            if repo.join(file).is_file() {
                return Some(lang.to_string());
            }
        }
    }
    if manifest_matches(&["tsconfig.json", "package.json"]) {
        return Some("TypeScript/JavaScript".to_string());
    }
    if manifest_matches(&[
        "pyproject.toml",
        "requirements.txt",
        "setup.py",
        "setup.cfg",
    ]) {
        return Some("Python".to_string());
    }
    if manifest_matches(&["go.mod"]) {
        return Some("Go".to_string());
    }
    if project_language
        .map(|l| l.trim().eq_ignore_ascii_case("python"))
        .unwrap_or(false)
        && edited_files
            .iter()
            .any(|f| f.to_ascii_lowercase().ends_with(".rs"))
    {
        return Some("Rust".to_string());
    }
    detect_language(repo_path, project_language, edited_files)
}

fn short_session_id(session_id: &str) -> String {
    let chars: Vec<char> = session_id.chars().collect();
    if chars.len() <= 10 {
        return session_id.to_string();
    }
    chars[chars.len() - 8..].iter().collect()
}

fn load_project_identity(conn: &Connection) -> Result<HashMap<i64, i64>> {
    let mut map = HashMap::new();
    if crate::adapters::table_exists(conn, "project_identity")? {
        let mut stmt =
            conn.prepare("SELECT project_id, canonical_project_id FROM project_identity")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        for (raw, canonical) in rows {
            map.insert(raw, canonical);
        }
    }
    Ok(map)
}

fn load_projects(conn: &Connection) -> Result<HashMap<i64, ProjectInfo>> {
    let mut map = HashMap::new();
    let mut stmt = conn.prepare(
        "SELECT id, name, root_path, git_remote, primary_language, manifests_json FROM projects",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (id, name, root_path, git_remote, primary_language, manifests_json) in rows {
        map.insert(
            id,
            ProjectInfo {
                name,
                root_path,
                git_remote,
                primary_language,
                manifests: parse_project_manifests(manifests_json.as_deref()),
            },
        );
    }
    Ok(map)
}

fn load_sessions(conn: &Connection, identity: &HashMap<i64, i64>) -> Result<Vec<SessionMeta>> {
    let mut stmt = conn.prepare(
        "SELECT id, source_name, project_id, title, cwd, started_at, ended_at
         FROM sessions
         WHERE project_id IS NOT NULL OR (cwd IS NOT NULL AND TRIM(cwd) != '')
         ORDER BY COALESCE(started_at, '') DESC, id ASC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<i64>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for (id, source_name, project_raw, title, cwd, started_at, ended_at) in rows {
        let project_canonical = project_raw.map(|p| *identity.get(&p).unwrap_or(&p));
        out.push(SessionMeta {
            id,
            source_name,
            project_raw,
            project_canonical,
            title,
            cwd,
            started_at,
            ended_at,
        });
    }
    Ok(out)
}

fn load_tool_call_errors(conn: &Connection) -> Result<HashMap<(String, i64), bool>> {
    let mut map = HashMap::new();
    let mut stmt = conn.prepare("SELECT session_id, event_seq, is_error FROM tool_calls")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let session_id: String = r.get(0)?;
        let event_seq: i64 = r.get(1)?;
        let is_error: i64 = r.get(2)?;
        map.insert((session_id, event_seq), is_error != 0);
    }
    Ok(map)
}

fn load_provenance(conn: &Connection) -> Result<HashMap<i64, (String, String)>> {
    let mut map = HashMap::new();
    if !crate::adapters::table_exists(conn, "event_metadata")? {
        return Ok(map);
    }
    let mut stmt = conn.prepare(
        "SELECT event_id, COALESCE(provenance,'unknown'), COALESCE(interaction_intent,'unknown_intent')
         FROM event_metadata",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        map.insert(r.get(0)?, (r.get(1)?, r.get(2)?));
    }
    Ok(map)
}

struct EventRow {
    event_id: i64,
    session_id: String,
    seq: i64,
    role: String,
    event_type: String,
    tool_name: Option<String>,
    content: String,
    is_error: bool,
}

fn load_events(conn: &Connection) -> Result<Vec<EventRow>> {
    let mut stmt = conn.prepare(
        "SELECT e.id, e.session_id, e.seq, e.role, e.event_type, e.tool_name,
                COALESCE(substr(e.content, 1, 4000), ''), e.is_error
         FROM events e
         JOIN sessions s ON s.id = e.session_id
         WHERE (e.event_type = 'tool_use'
                OR (e.role = 'user' AND e.event_type = 'message'
                    AND e.content IS NOT NULL AND TRIM(e.content) != ''))
           AND (s.project_id IS NOT NULL OR (s.cwd IS NOT NULL AND TRIM(s.cwd) != ''))
         ORDER BY e.session_id ASC, e.seq ASC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(EventRow {
                event_id: r.get(0)?,
                session_id: r.get(1)?,
                seq: r.get(2)?,
                role: r.get(3)?,
                event_type: r.get(4)?,
                tool_name: r.get(5)?,
                content: r.get(6)?,
                is_error: r.get::<_, i64>(7)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        text.to_string()
    } else {
        text.chars().take(max).collect()
    }
}

/// Everything discovery needs from the database, read in a single lock
/// window. Holding this struct requires no connection and no lock, so git
/// probes and upserts can run in separate phases.
pub struct DiscoverySnapshot {
    projects: HashMap<i64, ProjectInfo>,
    sessions: Vec<SessionMeta>,
    tool_errors: HashMap<(String, i64), bool>,
    provenance: HashMap<i64, (String, String)>,
    events: Vec<EventRow>,
}

/// Phase 1 (DB read): load all discovery inputs while the caller holds the
/// database connection.
pub fn load_discovery_snapshot(conn: &Connection) -> Result<DiscoverySnapshot> {
    let identity = load_project_identity(conn)?;
    let projects = load_projects(conn)?;
    let sessions = load_sessions(conn, &identity)?;
    let tool_errors = load_tool_call_errors(conn)?;
    let provenance = load_provenance(conn)?;
    let events = load_events(conn)?;
    Ok(DiscoverySnapshot {
        projects,
        sessions,
        tool_errors,
        provenance,
        events,
    })
}

/// Phase 2 (git probes + scoring): build candidates from a snapshot without a
/// database connection or lock. `git log --before` probes are deduplicated by
/// `(repo_path, started_at_day)`.
pub fn discover_candidates_from_snapshot(
    snapshot: DiscoverySnapshot,
) -> Result<Vec<EnvironmentCandidate>> {
    let DiscoverySnapshot {
        projects,
        sessions,
        tool_errors,
        provenance,
        events,
    } = snapshot;

    let mut activities: HashMap<String, SessionActivity> = HashMap::new();
    for ev in events {
        let activity = activities.entry(ev.session_id.clone()).or_default();
        if ev.event_type == "tool_use" {
            let tool = ev.tool_name.as_deref().unwrap_or("");
            let args = parse_json(&ev.content);
            if is_edit_tool(tool) {
                activity.edit_count += 1;
                if let Some(path) = args.as_ref().and_then(extract_path) {
                    if activity.edited_files.len() < 50
                        && !activity.edited_files.iter().any(|p| p == &path)
                    {
                        activity.edited_files.push(path);
                    }
                }
            } else if is_shell_tool(tool) {
                if let Some(cmd) = args.as_ref().and_then(extract_command) {
                    if let Some(clean_cmd) = extract_clean_test_command(&cmd) {
                        let key = normalize_command(&clean_cmd);
                        let display = display_command(&clean_cmd);
                        let entry = activity
                            .test_command_counts
                            .entry(key.clone())
                            .or_insert_with(|| (display.clone(), 0));
                        entry.1 += 1;
                        if activity.test_commands.len() < 20
                            && !activity.test_commands.iter().any(|c| c == &display)
                        {
                            activity.test_commands.push(display);
                        }
                        activity.test_runs += 1;
                        let is_error = tool_errors
                            .get(&(ev.session_id.clone(), ev.seq))
                            .copied()
                            .unwrap_or(ev.is_error);
                        if is_error {
                            activity.test_failures += 1;
                        }
                        let previous_failed = activity
                            .last_test_failed
                            .get(&key)
                            .copied()
                            .unwrap_or(false);
                        if previous_failed && !is_error {
                            activity.fail_to_pass += 1;
                        }
                        activity.last_test_failed.insert(key, is_error);
                    }
                }
            }
        } else if ev.role == "user" && ev.event_type == "message" {
            if let Some((prov, intent)) = provenance.get(&ev.event_id) {
                if !matches!(prov.as_str(), "human" | "unknown") || intent == "control_message" {
                    continue;
                }
            }
            if is_substantive_objective(&ev.content) {
                let score = objective_score(&ev.content);
                let should_replace = activity
                    .objective_score
                    .map(|previous| score > previous)
                    .unwrap_or(true);
                if should_replace {
                    activity.objective = Some(truncate_chars(ev.content.trim(), 2000));
                    activity.objective_score = Some(score);
                }
            }
        }
    }

    // Dedupe `git log --before` subprocess probes across candidates by
    // (repo_path, started_at_day).
    let mut probe_cache = StartingCommitCache::new();
    let mut candidates: Vec<EnvironmentCandidate> = Vec::new();
    for session in sessions {
        let activity = activities.remove(&session.id).unwrap_or_default();
        let canonical_project = session.project_canonical.or(session.project_raw);
        let project = canonical_project.and_then(|id| projects.get(&id));
        let repo_path = project
            .map(|p| p.root_path.clone())
            .or_else(|| session.cwd.clone())
            .map(|p| p.trim().to_string())
            .filter(|p| !p.is_empty());
        let repo_path_ref = repo_path.as_deref().map(Path::new);
        let git_repo = repo_path_ref
            .map(|p| p.join(".git").exists())
            .unwrap_or(false);
        let repo_exists = repo_path_ref.map(|p| p.exists()).unwrap_or(false);
        let project_manifests = project.map(|p| p.manifests.clone()).unwrap_or_default();
        let language = detect_language_for_candidate(
            repo_path_ref,
            project.and_then(|p| p.primary_language.as_deref()),
            &project_manifests,
            &activity.edited_files,
            &activity.test_commands,
        );
        let verify_cmd = activity
            .test_command_counts
            .values()
            .max_by(|a, b| a.1.cmp(&b.1))
            .map(|(display, _)| display.clone());

        let mut score = 0i64;
        let mut reasons: Vec<String> = Vec::new();
        if git_repo {
            score += 4;
            reasons.push("local_git_repository".to_string());
        } else if repo_exists {
            score += 1;
            reasons.push("workspace_path_available_without_git".to_string());
        }
        if activity.edit_count > 0 {
            score += 2 + activity.edit_count.min(3);
            reasons.push(format!("file_edits:{}", activity.edit_count));
        }
        if activity.test_runs > 0 {
            score += 3;
            reasons.push(format!("deterministic_test_runs:{}", activity.test_runs));
        }
        if activity.fail_to_pass > 0 {
            score += 3;
            reasons.push(format!(
                "fail_to_pass_transitions:{}",
                activity.fail_to_pass
            ));
        }
        if activity.objective.is_some() {
            score += 2;
            reasons.push("filtered_human_objective".to_string());
        }
        if language.is_some() {
            score += 1;
            reasons.push("programming_language_detected".to_string());
        }
        if !project_manifests.is_empty() {
            score += 1;
            reasons.push("project_manifest_metadata".to_string());
        }
        if score < 3 {
            continue;
        }

        let project_name = project.map(|p| p.name.clone());
        let name = format!(
            "{} [{}]",
            project_name
                .clone()
                .unwrap_or_else(|| "Unassigned project".to_string()),
            short_session_id(&session.id)
        );
        let subject = ChecklistSubject {
            source_session_id: Some(session.id.clone()),
            repo_path: repo_path.clone(),
            language: language.clone(),
            verify_cmd: verify_cmd.clone(),
            base_commit: None,
            status: "candidate".to_string(),
            objective: activity.objective.clone(),
            session_title: session.title.clone(),
            started_at: session.started_at.clone(),
            test_commands: activity.test_commands.clone(),
            test_runs: activity.test_runs,
            test_failures: activity.test_failures,
            fail_to_pass: activity.fail_to_pass,
            project_manifests: project_manifests.clone(),
            verifier_path: None,
            fail_to_pass_verified: false,
        };
        let evaluation = evaluate_with_probe_cache(&subject, &mut probe_cache);
        let origin = if git_repo {
            ORIGIN_RECONSTRUCTED
        } else {
            ORIGIN_DERIVED
        };
        let base_commit = evaluation.suggested_base_commit.clone();
        let spec = CandidateSpec {
            objective: activity.objective,
            session_title: session.title,
            source_name: Some(session.source_name),
            started_at: session.started_at,
            ended_at: session.ended_at,
            test_commands: activity.test_commands,
            test_runs: activity.test_runs,
            test_failures: activity.test_failures,
            fail_to_pass: activity.fail_to_pass,
            edit_count: activity.edit_count,
            edited_files: activity.edited_files,
            suggested_base_commit: evaluation.suggested_base_commit,
            project_name,
            project_root: repo_path.clone(),
            git_remote: project.and_then(|p| p.git_remote.clone()),
            manifests: project_manifests,
            score,
            ranking_reasons: reasons,
        };
        candidates.push(EnvironmentCandidate {
            session_id: session.id,
            project_id: canonical_project,
            name,
            origin: origin.to_string(),
            origin_label: origin_label(origin).to_string(),
            origin_description: origin_description(origin).to_string(),
            repo_path,
            language,
            verify_cmd,
            base_commit,
            checklist: evaluation.items,
            readiness: evaluation.summary,
            spec,
        });
    }

    candidates.sort_by(|a, b| {
        b.spec
            .score
            .cmp(&a.spec.score)
            .then_with(|| b.spec.fail_to_pass.cmp(&a.spec.fail_to_pass))
            .then_with(|| b.spec.test_runs.cmp(&a.spec.test_runs))
            .then_with(|| a.session_id.cmp(&b.session_id))
    });
    candidates.truncate(50);
    Ok(candidates)
}

/// Convenience wrapper for tests and internal callers that already hold the
/// connection: read a snapshot, then build candidates from it.
#[cfg(test)]
pub fn discover_candidates(conn: &Connection) -> Result<Vec<EnvironmentCandidate>> {
    discover_candidates_from_snapshot(load_discovery_snapshot(conn)?)
}

pub fn summarize_candidates(candidates: &[EnvironmentCandidate]) -> EnvironmentSummary {
    let mut summary = EnvironmentSummary::default();
    for candidate in candidates {
        let row = summarize_checklist(&candidate.checklist, "candidate");
        add_summary_counts(&mut summary, &row);
    }
    summary
}

fn merge_spec_json(existing: Option<&str>, new_spec: &str) -> String {
    let Ok(new_value) = serde_json::from_str::<serde_json::Value>(new_spec) else {
        return new_spec.to_string();
    };
    if let Some(existing) = existing {
        if let Ok(serde_json::Value::Object(mut old_map)) =
            serde_json::from_str::<serde_json::Value>(existing)
        {
            if let serde_json::Value::Object(new_map) = new_value {
                for (k, v) in new_map {
                    old_map.insert(k, v);
                }
                if let Ok(s) = serde_json::to_string(&serde_json::Value::Object(old_map)) {
                    return s;
                }
            }
        }
    }
    new_spec.to_string()
}

fn lookup_task_id(conn: &Connection, session_id: &str) -> Option<i64> {
    if !crate::adapters::table_exists(conn, "tasks").ok()? {
        return None;
    }
    let columns = crate::adapters::table_columns(conn, "tasks").ok()?;
    if !columns.iter().any(|c| c == "session_id") {
        return None;
    }
    conn.query_row(
        "SELECT id FROM tasks WHERE session_id = ?1 LIMIT 1",
        params![session_id],
        |r| r.get::<_, i64>(0),
    )
    .optional()
    .ok()
    .flatten()
}

pub fn upsert_candidates(conn: &Connection, candidates: &[EnvironmentCandidate]) -> Result<i64> {
    let now = now_rfc3339();
    let mut upserted = 0i64;
    for candidate in candidates {
        let spec_json = serde_json::to_string(&candidate.spec)?;
        let readiness_json = serde_json::to_string(&candidate.readiness)?;
        let checklist_json = serde_json::to_string(&candidate.checklist)?;
        let task_id = lookup_task_id(conn, &candidate.session_id);
        #[allow(clippy::type_complexity)]
        let existing: Option<(
            i64,
            Option<String>,
            Option<String>,
            String,
            Option<String>,
        )> = conn
            .query_row(
                "SELECT id, base_commit, verify_cmd, status, spec_json
                 FROM environments WHERE source_session_id = ?1 ORDER BY id ASC LIMIT 1",
                params![candidate.session_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )
            .optional()?;
        if let Some((id, old_base, old_verify, old_status, old_spec)) = existing {
            let base = old_base
                .filter(|s| !s.trim().is_empty())
                .or_else(|| candidate.base_commit.clone());
            let verify = match old_verify.filter(|s| !s.trim().is_empty()) {
                Some(old) if is_clean_verify_command(&old) => Some(old),
                _ => candidate.verify_cmd.clone(),
            };
            let status = if old_status.trim().is_empty() || old_status == "candidate" {
                "candidate".to_string()
            } else {
                old_status
            };
            let merged_spec = merge_spec_json(old_spec.as_deref(), &spec_json);
            conn.execute(
                "UPDATE environments SET
                    task_id = COALESCE(?1, task_id),
                    project_id = ?2,
                    name = ?3,
                    origin = ?4,
                    source_session_id = ?5,
                    repo_path = ?6,
                    language = ?7,
                    verify_cmd = ?8,
                    base_commit = ?9,
                    readiness_json = ?10,
                    spec_json = ?11,
                    checklist_json = ?12,
                    status = ?13,
                    updated_at = ?14
                 WHERE id = ?15",
                params![
                    task_id,
                    candidate.project_id,
                    candidate.name,
                    candidate.origin,
                    candidate.session_id,
                    candidate.repo_path,
                    candidate.language,
                    verify,
                    base,
                    readiness_json,
                    merged_spec,
                    checklist_json,
                    status,
                    now,
                    id
                ],
            )?;
        } else {
            conn.execute(
                "INSERT INTO environments (
                    task_id, project_id, name, origin, source_session_id, repo_path,
                    language, verify_cmd, base_commit, readiness_json, spec_json,
                    verifier_path, checklist_json, status, docker_available,
                    created_at, updated_at
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,NULL,?12,'candidate',0,?13,?13)",
                params![
                    task_id,
                    candidate.project_id,
                    candidate.name,
                    candidate.origin,
                    candidate.session_id,
                    candidate.repo_path,
                    candidate.language,
                    candidate.verify_cmd,
                    candidate.base_commit,
                    readiness_json,
                    spec_json,
                    checklist_json,
                    now
                ],
            )?;
        }
        upserted += 1;
    }
    Ok(upserted)
}

#[cfg(test)]
pub fn discover_and_upsert(conn: &Connection) -> Result<DiscoveryResponse> {
    let candidates = discover_candidates(conn)?;
    let summary = summarize_candidates(&candidates);
    let upserted = upsert_candidates(conn, &candidates)?;
    Ok(DiscoveryResponse {
        summary,
        candidates,
        upserted,
        generated_at: now_rfc3339(),
    })
}

fn row_to_record(row: &rusqlite::Row<'_>) -> rusqlite::Result<EnvironmentRecord> {
    let id: i64 = row.get(0)?;
    let task_id: Option<i64> = row.get(1)?;
    let project_id: Option<i64> = row.get(2)?;
    let project_name: Option<String> = row.get(3)?;
    let name: String = row.get(4)?;
    let origin_raw: String = row
        .get::<_, Option<String>>(5)?
        .unwrap_or_else(|| "reconstructed".to_string());
    let origin = normalize_origin(&origin_raw);
    let source_session_id: Option<String> = row.get(6)?;
    let repo_path: Option<String> = row.get(7)?;
    let language: Option<String> = row.get(8)?;
    let verify_cmd: Option<String> = row.get(9)?;
    let base_commit: Option<String> = row.get(10)?;
    let end_commit: Option<String> = row.get(11)?;
    let test_patch: Option<String> = row.get(12)?;
    let code_patch: Option<String> = row.get(13)?;
    let fail_to_pass_verified: i64 = row.get(14)?;
    let last_verified_at: Option<String> = row.get(15)?;
    let status: String = row.get(16)?;
    let verifier_path: Option<String> = row.get(17)?;
    let spec_json: Option<String> = row.get(18)?;
    let readiness_json: Option<String> = row.get(19)?;
    let checklist_json: Option<String> = row.get(20)?;
    let docker_available: i64 = row.get(21)?;
    let created_at: String = row.get(22)?;
    let updated_at: Option<String> = row.get(23)?;
    let checklist = checklist_from_json(checklist_json.as_deref());
    let readiness = readiness_from_json(readiness_json.as_deref());
    let spec = spec_json
        .as_deref()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok());
    Ok(EnvironmentRecord {
        id,
        task_id,
        project_id,
        project_name,
        name,
        origin_label: origin_label(&origin).to_string(),
        origin_description: origin_description(&origin).to_string(),
        origin,
        source_session_id,
        repo_path,
        language,
        verify_cmd,
        base_commit,
        end_commit,
        test_patch,
        code_patch,
        fail_to_pass_verified: fail_to_pass_verified != 0,
        last_verified_at,
        status,
        verifier_path,
        spec_json,
        readiness_json,
        checklist_json,
        docker_available: docker_available != 0,
        created_at,
        updated_at,
        checklist,
        readiness,
        spec,
    })
}

const ENV_SELECT: &str = "SELECT e.id, e.task_id, e.project_id, p.name, e.name, e.origin,
        e.source_session_id, e.repo_path, e.language, e.verify_cmd, e.base_commit,
        e.end_commit, e.test_patch, e.code_patch, e.fail_to_pass_verified, e.last_verified_at,
        e.status, e.verifier_path, e.spec_json, e.readiness_json, e.checklist_json,
        e.docker_available, e.created_at, e.updated_at
 FROM environments e LEFT JOIN projects p ON p.id = e.project_id";

pub fn list_environments(
    conn: &Connection,
    status_filter: Option<&str>,
) -> Result<Vec<EnvironmentRecord>> {
    let status = status_filter.map(str::trim).filter(|s| !s.is_empty());
    let sql = format!(
        "{ENV_SELECT} WHERE (?1 IS NULL OR e.status = ?1) ORDER BY COALESCE(e.updated_at, e.created_at) DESC, e.id DESC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params![status], row_to_record)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn get_environment(conn: &Connection, id: i64) -> Result<Option<EnvironmentRecord>> {
    let sql = format!("{ENV_SELECT} WHERE e.id = ?1");
    let record = conn
        .query_row(&sql, params![id], row_to_record)
        .optional()?;
    Ok(record)
}

pub fn summarize_inventory(rows: &[EnvironmentRecord]) -> EnvironmentSummary {
    let mut summary = EnvironmentSummary::default();
    for row in rows {
        let row_summary = summarize_checklist(&row.checklist, &row.status);
        add_summary_counts(&mut summary, &row_summary);
    }
    summary
}

pub fn get_environment_detail(conn: &Connection, id: i64) -> Result<Option<EnvironmentDetail>> {
    let Some(record) = get_environment(conn, id)? else {
        return Ok(None);
    };
    let candidate_commits: Vec<CandidateCommit> = record
        .repo_path
        .as_deref()
        .map(Path::new)
        .map(|repo| {
            let started_at = record
                .spec
                .as_ref()
                .and_then(|s| s.get("started_at"))
                .and_then(|v| v.as_str());
            let ended_at = record
                .spec
                .as_ref()
                .and_then(|s| s.get("ended_at"))
                .and_then(|v| v.as_str());
            super::readiness::probe_candidate_commits(repo, started_at, ended_at)
        })
        .unwrap_or_default();
    let dependency_chips = super::backend::detect_dependency_chips(record.repo_path.as_deref());
    let verify_cmd_warning = super::backend::verify_cmd_shell_warning(record.verify_cmd.as_deref());
    Ok(Some(EnvironmentDetail {
        environment: record,
        candidate_commits,
        dependency_chips,
        verify_cmd_warning,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::environments::ChecklistStatus;
    use std::fs;
    use std::process::Command;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../migrations/001_initial.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../../migrations/008_environments_lab.sql"))
            .unwrap();
        crate::database::ensure_environment_execution_columns(&conn).unwrap();
        conn
    }

    fn temp_dir(label: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "palinex_env_discovery_{label}_{}_{}",
            std::process::id(),
            nanos
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn run_git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .status()
            .expect("git");
        assert!(status.success(), "git {:?} failed", args);
    }

    fn commit_with_date(
        dir: &Path,
        file: &str,
        content: &str,
        message: &str,
        date: &str,
    ) -> String {
        if let Some(parent) = dir.join(file).parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(dir.join(file), content).unwrap();
        run_git(dir, &["add", file]);
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["commit", "-q", "-m", message])
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .status()
            .expect("commit");
        assert!(status.success());
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn seed_fixture(conn: &Connection, repo_dir: &Path) {
        conn.execute(
            "INSERT INTO projects (id, name, root_path, primary_language, manifests_json, created_at, updated_at)
             VALUES (1, 'fixture-project', ?1, 'Rust', '[\"Cargo.toml\"]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            params![repo_dir.display().to_string()],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, source_name, project_id, title, primary_model, started_at, ended_at, tool_call_count)
             VALUES ('sess-fixture', 'claude_code', 1, 'Fix parser', 'claude-opus-5-5', '2026-01-03T00:00:00Z', '2026-01-04T00:00:00Z', 3)",
            [],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO events (session_id, seq, timestamp, role, event_type, tool_name, content, is_error) VALUES
                ('sess-fixture', 1, '2026-01-03T00:00:01Z', 'user', 'message', NULL, 'Add a parser test and fix the failing cargo test in this repository.', 0),
                ('sess-fixture', 2, '2026-01-03T00:00:02Z', 'assistant', 'tool_use', 'Edit', '{\"file_path\":\"src/lib.rs\"}', 0),
                ('sess-fixture', 3, '2026-01-03T00:00:03Z', 'assistant', 'tool_use', 'Bash', '{\"command\":\"cargo test\"}', 0),
                ('sess-fixture', 4, '2026-01-03T00:00:04Z', 'assistant', 'tool_use', 'Bash', '{\"command\":\"cargo test\"}', 0);
             INSERT INTO tool_calls (session_id, event_seq, tool_name, is_error, timestamp) VALUES
                ('sess-fixture', 3, 'Bash', 1, '2026-01-03T00:00:03Z'),
                ('sess-fixture', 4, 'Bash', 0, '2026-01-03T00:00:04Z');",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, source_name, project_id, cwd, title, primary_model, started_at, tool_call_count)
             VALUES ('sess-derived', 'claude_code', NULL, '/tmp/palinex_nonexistent_derived_repo', 'Remote work', 'claude-opus-5-5', '2026-01-02T00:00:00Z', 1)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events (session_id, seq, timestamp, role, event_type, tool_name, content) VALUES
                ('sess-derived', 1, '2026-01-02T00:00:01Z', 'user', 'message', NULL, 'Please add a regression test for the parser edge case.')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO events (session_id, seq, timestamp, role, event_type, tool_name, content) VALUES
                ('sess-derived', 2, '2026-01-02T00:00:02Z', 'assistant', 'tool_use', 'Bash', '{\"command\":\"pytest -q\"}')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO tool_calls (session_id, event_seq, tool_name, is_error, timestamp) VALUES ('sess-derived', 2, 'Bash', 1, '2026-01-02T00:00:02Z')",
            [],
        )
        .unwrap();
    }

    #[test]
    fn discovers_candidates_with_commit_recovery_readiness_and_upsert() {
        let dir = temp_dir("repo");
        run_git(&dir, &["init", "-q"]);
        run_git(&dir, &["config", "user.email", "fixture@example.test"]);
        run_git(&dir, &["config", "user.name", "Fixture"]);
        let before = commit_with_date(
            &dir,
            "Cargo.toml",
            "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\n",
            "before session",
            "2026-01-01T10:00:00Z",
        );
        let _after = commit_with_date(
            &dir,
            "src/lib.rs",
            "pub fn answer() -> i32 { 42 }\n",
            "after session",
            "2026-01-05T10:00:00Z",
        );
        let conn = test_db();
        seed_fixture(&conn, &dir);
        let candidates = discover_candidates(&conn).unwrap();
        let primary = candidates
            .iter()
            .find(|c| c.session_id == "sess-fixture")
            .expect("fixture candidate");
        assert_eq!(primary.origin, ORIGIN_RECONSTRUCTED);
        assert_eq!(primary.base_commit.as_deref(), Some(before.as_str()));
        assert_eq!(primary.verify_cmd.as_deref(), Some("cargo test"));
        assert_eq!(primary.spec.test_runs, 2);
        assert_eq!(primary.spec.test_failures, 1);
        assert_eq!(primary.spec.fail_to_pass, 1);
        assert!(primary.spec.edit_count >= 1);
        assert!(primary
            .spec
            .objective
            .as_deref()
            .unwrap()
            .contains("parser"));
        let get = |key: &str| primary.checklist.iter().find(|i| i.key == key).unwrap();
        assert_eq!(
            get("developer_objective").status,
            ChecklistStatus::Available
        );
        assert_eq!(
            get("repository_available").status,
            ChecklistStatus::Available
        );
        assert_eq!(
            get("programming_language").status,
            ChecklistStatus::Available
        );
        assert_eq!(
            get("historical_test_evidence").status,
            ChecklistStatus::Available
        );
        assert_eq!(get("starting_commit").status, ChecklistStatus::Available);
        assert_eq!(
            get("dependency_specification").status,
            ChecklistStatus::Available
        );
        assert_eq!(get("independent_verifier").status, ChecklistStatus::Partial);
        assert!(primary.readiness.reconstruction_ready);
        assert!(!primary.readiness.independently_verified);

        let derived = candidates
            .iter()
            .find(|c| c.session_id == "sess-derived")
            .expect("derived candidate");
        assert_eq!(derived.origin, ORIGIN_DERIVED);
        assert_eq!(derived.origin_label, "Derived");
        assert!(derived.base_commit.is_none());
        assert_eq!(
            derived
                .checklist
                .iter()
                .find(|i| i.key == "repository_available")
                .unwrap()
                .status,
            ChecklistStatus::Missing
        );
        assert!(!derived.readiness.reconstruction_ready);

        let response = discover_and_upsert(&conn).unwrap();
        assert_eq!(response.upserted, candidates.len() as i64);
        assert!(response.summary.discovered_candidates >= 1);
        assert!(response.summary.workspace_available >= 1);
        assert!(response.summary.acceptance_evidence >= 1);
        assert!(response.summary.reconstruction_ready >= 1);
        assert_eq!(response.summary.independently_verified, 0);

        // Re-running discovery updates existing rows instead of duplicating them.
        let second = discover_and_upsert(&conn).unwrap();
        assert_eq!(second.upserted, candidates.len() as i64);
        let rows = list_environments(&conn, None).unwrap();
        assert_eq!(rows.len(), candidates.len());
        let primary_row = rows
            .iter()
            .find(|r| r.source_session_id.as_deref() == Some("sess-fixture"))
            .expect("persisted fixture environment");
        let detail = get_environment_detail(&conn, primary_row.id)
            .unwrap()
            .unwrap();
        assert!(!detail.candidate_commits.is_empty());
        assert!(detail
            .candidate_commits
            .iter()
            .any(|c| c.sha == before && c.label == "before_session_start"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn upsert_resanitizes_polluted_verify_cmd_and_preserves_clean_custom_edit() {
        let conn = test_db();
        conn.execute(
            "INSERT INTO environments (
                name, origin, source_session_id, verify_cmd, readiness_json, spec_json,
                checklist_json, status, docker_available, created_at, updated_at
             ) VALUES ('polluted', 'reconstructed', 'sess-sanitize',
                       'find . -name .pytest_cache && cd /abs && cargo test | tail -6',
                       '{}', '{}', '[]', 'candidate', 0,
                       '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        let mut candidate = EnvironmentCandidate {
            session_id: "sess-sanitize".to_string(),
            project_id: None,
            name: "polluted".to_string(),
            origin: ORIGIN_RECONSTRUCTED.to_string(),
            origin_label: "Reconstructed".to_string(),
            origin_description: String::new(),
            repo_path: None,
            language: Some("Rust".to_string()),
            verify_cmd: Some("cargo test".to_string()),
            base_commit: None,
            checklist: Vec::new(),
            readiness: ReadinessSummary::default(),
            spec: CandidateSpec::default(),
        };
        upsert_candidates(&conn, std::slice::from_ref(&candidate)).unwrap();
        let verify: Option<String> = conn
            .query_row(
                "SELECT verify_cmd FROM environments WHERE source_session_id = 'sess-sanitize'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(verify.as_deref(), Some("cargo test"));

        // A clean custom user edit is preserved even when discovery suggests a different command.
        conn.execute(
            "UPDATE environments SET verify_cmd = 'cargo test --all-features' WHERE source_session_id = 'sess-sanitize'",
            [],
        )
        .unwrap();
        candidate.verify_cmd = Some("cargo test".to_string());
        upsert_candidates(&conn, &[candidate]).unwrap();
        let verify: Option<String> = conn
            .query_row(
                "SELECT verify_cmd FROM environments WHERE source_session_id = 'sess-sanitize'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(verify.as_deref(), Some("cargo test --all-features"));
    }

    #[test]
    fn sanitizes_test_commands_and_prefers_rust_manifests() {
        assert_eq!(
            extract_clean_test_command("time cargo test 2>$null").as_deref(),
            Some("cargo test")
        );
        assert_eq!(
            extract_clean_test_command("timeout 30 cargo test 2>&1 | Select-Object -Last 20")
                .as_deref(),
            Some("cargo test")
        );
        assert_eq!(
            extract_clean_test_command("ENV=val pytest -q | tail -5").as_deref(),
            Some("pytest -q")
        );
        assert!(extract_clean_test_command("pytest $(cat /tmp/fail_files.txt").is_none());
        assert!(extract_clean_test_command("S=/c/Users/me/project").is_none());

        let dir = temp_dir("lang");
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname=\"fixture\"\nversion=\"0.1.0\"\n",
        )
        .unwrap();
        fs::write(dir.join("pyproject.toml"), "[project]\nname=\"fixture\"\n").unwrap();
        let lang = detect_language_for_candidate(
            Some(&dir),
            Some("Python"),
            &["pyproject.toml".to_string()],
            &[],
            &[],
        );
        assert_eq!(lang.as_deref(), Some("Rust"));
        let lang2 = detect_language_for_candidate(
            None,
            Some("Python"),
            &[],
            &[],
            &["cargo test".to_string()],
        );
        assert_eq!(lang2.as_deref(), Some("Rust"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn substantive_objective_filter_rejects_chat_fragments_and_accepts_engineering_prompts() {
        for fragment in [
            "Done, push it",
            "I'll test first",
            "okay what code is public",
            "Reply with exactly OK",
            "Reply with exactly OK and nothing else",
            "looks good",
            "commit it",
            "thanks",
            "lgtm",
        ] {
            assert!(
                !is_substantive_objective(fragment),
                "fragment should be rejected: {fragment}"
            );
        }
        for objective in [
            "Fix the parser bug in src/parser.rs so malformed input returns a clear error.",
            "Add a regression test for the parser edge case and update the module exports.",
            "Implement token refresh handling in the API client and cover it with unit tests.",
        ] {
            assert!(
                is_substantive_objective(objective),
                "objective should be accepted: {objective}"
            );
        }
    }

    #[test]
    fn discovery_selects_substantive_objective_from_any_human_message() {
        let conn = test_db();
        conn.execute(
            "INSERT INTO projects (id, name, root_path, primary_language, manifests_json, created_at, updated_at)
             VALUES (1, 'fixture-project', '/tmp/palinex_nonexistent_objective_repo', 'Rust', '[\"Cargo.toml\"]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, source_name, project_id, title, primary_model, started_at, tool_call_count)
             VALUES ('sess-objective', 'claude_code', 1, 'Parser fix', 'claude-opus-5-5', '2026-01-03T00:00:00Z', 3)",
            [],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO events (session_id, seq, timestamp, role, event_type, tool_name, content, is_error) VALUES
                ('sess-objective', 1, '2026-01-03T00:00:01Z', 'user', 'message', NULL, 'Done, push it', 0),
                ('sess-objective', 2, '2026-01-03T00:00:02Z', 'user', 'message', NULL, 'I''ll test first', 0),
                ('sess-objective', 3, '2026-01-03T00:00:03Z', 'assistant', 'tool_use', 'Edit', '{\"file_path\":\"src/lib.rs\"}', 0),
                ('sess-objective', 4, '2026-01-03T00:00:04Z', 'user', 'message', NULL, 'Fix the parser edge case in src/lib.rs and add a regression test for it.', 0),
                ('sess-objective', 5, '2026-01-03T00:00:05Z', 'assistant', 'tool_use', 'Bash', '{\"command\":\"cargo test\"}', 0);
             INSERT INTO tool_calls (session_id, event_seq, tool_name, is_error, timestamp)
                VALUES ('sess-objective', 5, 'Bash', 1, '2026-01-03T00:00:05Z');",
        )
        .unwrap();
        let candidates = discover_candidates(&conn).unwrap();
        let candidate = candidates
            .iter()
            .find(|c| c.session_id == "sess-objective")
            .expect("objective candidate");
        let objective = candidate
            .spec
            .objective
            .as_deref()
            .expect("substantive objective");
        assert!(objective.contains("parser edge case"), "{objective}");
    }

    #[test]
    fn discovery_leaves_objective_missing_when_only_chat_fragments_exist() {
        let conn = test_db();
        conn.execute(
            "INSERT INTO projects (id, name, root_path, primary_language, manifests_json, created_at, updated_at)
             VALUES (1, 'fixture-project', '/tmp/palinex_nonexistent_chat_repo', 'Rust', '[\"Cargo.toml\"]', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO sessions (id, source_name, project_id, title, primary_model, started_at, tool_call_count)
             VALUES ('sess-chat', 'claude_code', 1, NULL, 'claude-opus-5-5', '2026-01-03T00:00:00Z', 3)",
            [],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO events (session_id, seq, timestamp, role, event_type, tool_name, content, is_error) VALUES
                ('sess-chat', 1, '2026-01-03T00:00:01Z', 'user', 'message', NULL, 'Done, push it', 0),
                ('sess-chat', 2, '2026-01-03T00:00:02Z', 'user', 'message', NULL, 'I''ll test first', 0),
                ('sess-chat', 3, '2026-01-03T00:00:03Z', 'user', 'message', NULL, 'okay what code is public', 0),
                ('sess-chat', 4, '2026-01-03T00:00:04Z', 'user', 'message', NULL, 'Reply with exactly OK', 0),
                ('sess-chat', 5, '2026-01-03T00:00:05Z', 'assistant', 'tool_use', 'Edit', '{\"file_path\":\"src/lib.rs\"}', 0),
                ('sess-chat', 6, '2026-01-03T00:00:06Z', 'assistant', 'tool_use', 'Bash', '{\"command\":\"cargo test\"}', 0);
             INSERT INTO tool_calls (session_id, event_seq, tool_name, is_error, timestamp)
                VALUES ('sess-chat', 6, 'Bash', 1, '2026-01-03T00:00:06Z');",
        )
        .unwrap();
        let candidates = discover_candidates(&conn).unwrap();
        let candidate = candidates
            .iter()
            .find(|c| c.session_id == "sess-chat")
            .expect("chat candidate");
        assert!(candidate.spec.objective.is_none());
        assert_eq!(
            candidate
                .checklist
                .iter()
                .find(|item| item.key == "developer_objective")
                .map(|item| item.status),
            Some(ChecklistStatus::Missing)
        );
    }
}
