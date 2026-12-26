//! Deterministic extraction of commands, prerequisites, preferences,
//! constraints, entrypoints, failures, and recovery links from local sessions.
//!
//! Extracted content is always data. Nothing in this module executes commands
//! recovered from history.

use rusqlite::{params, Connection};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

use crate::provenance::{classify_session, ProvenanceInput};
use crate::redaction::{RedactionPolicy, Redactor};

use super::schema::{CommandOutcome, Confidence, EnvironmentScope, FreshnessState, KnowledgeKind};

// Re-export-friendly local evidence type (kept separate from schema imports).
#[derive(Debug, Clone)]
pub struct EvidenceCandidate {
    pub session_id: String,
    pub event_id: i64,
    pub role: String,
    pub observed_at: Option<String>,
    pub snippet: String,
    pub outcome: String,
}

#[derive(Debug, Clone)]
pub struct KnowledgeCandidate {
    pub kind: KnowledgeKind,
    pub normalized_content: String,
    pub display_content: String,
    pub relevant_paths: Vec<String>,
    pub environment_scope: EnvironmentScope,
    pub desired_freshness: FreshnessState,
    pub desired_confidence: Confidence,
    pub allow_unconfirmed: bool,
    pub evidence: EvidenceCandidate,
}

#[derive(Debug, Clone)]
pub struct FailureObs {
    pub session_id: String,
    pub event_id: i64,
    pub seq: i64,
    pub observed_at: Option<String>,
    pub signature: String,
    pub signature_display: String,
    pub failed_family: Option<String>,
    pub failed_command_display: Option<String>,
    pub relevant_paths: Vec<String>,
    pub snippet: String,
}

#[derive(Debug, Clone)]
pub struct SuccessObs {
    pub session_id: String,
    pub event_id: i64,
    pub seq: i64,
    pub observed_at: Option<String>,
    pub command_display: String,
    pub command_normalized: String,
    pub command_family: Option<String>,
    pub relevant_paths: Vec<String>,
    pub environment_scope: EnvironmentScope,
    pub snippet: String,
}

#[derive(Debug, Clone)]
pub enum TimelineItem {
    Failure(FailureObs),
    Success(SuccessObs),
}

#[derive(Debug, Clone, Default)]
pub struct SessionExtraction {
    pub candidates: Vec<KnowledgeCandidate>,
    pub timeline: Vec<TimelineItem>,
}

#[derive(Debug, Clone)]
pub struct SessionRow {
    pub id: String,
    pub source_name: String,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub project_id: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct EventRow {
    pub id: i64,
    pub session_id: String,
    pub seq: i64,
    pub timestamp: Option<String>,
    pub role: String,
    pub event_type: String,
    pub content: String,
    pub tool_name: Option<String>,
    pub is_error: bool,
}

#[derive(Debug, Clone)]
struct ToolUseInfo {
    session_id: String,
    event_id: i64,
    seq: i64,
    timestamp: Option<String>,
    tool_name: String,
    content: String,
    command: Option<String>,
    file_path: Option<String>,
    is_shell: bool,
    is_error: bool,
    result_event_id: Option<i64>,
    result_content: Option<String>,
}

#[derive(Debug, Clone)]
struct PrerequisiteCandidate {
    kind: KnowledgeKind,
    display_content: String,
    environment_scope: EnvironmentScope,
}

pub fn load_project_sessions(
    conn: &Connection,
    canonical_project_id: i64,
    has_identity: bool,
) -> Result<Vec<SessionRow>, anyhow::Error> {
    let scope = super::schema::session_scope_clause("s", has_identity);
    let sql = format!(
        "SELECT s.id, s.source_name, s.started_at, s.ended_at, s.project_id
         FROM sessions s
         WHERE {scope}
         ORDER BY COALESCE(s.started_at, s.ended_at, '') ASC, s.id ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![canonical_project_id], |r| {
        Ok(SessionRow {
            id: r.get(0)?,
            source_name: r.get(1)?,
            started_at: r.get(2)?,
            ended_at: r.get(3)?,
            project_id: r.get(4)?,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn session_event_stats(
    conn: &Connection,
    session_id: &str,
) -> Result<(i64, i64), anyhow::Error> {
    let (count, last_id): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(MAX(id), 0) FROM events WHERE session_id = ?1",
        params![session_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok((count, last_id))
}

pub fn load_session_events(
    conn: &Connection,
    session_id: &str,
) -> Result<Vec<EventRow>, anyhow::Error> {
    let mut stmt = conn.prepare(
        "SELECT id, session_id, seq, timestamp, role, event_type, COALESCE(content,''),
                tool_name, COALESCE(is_error,0)
         FROM events WHERE session_id = ?1 ORDER BY seq ASC, id ASC",
    )?;
    let rows = stmt.query_map(params![session_id], |r| {
        Ok(EventRow {
            id: r.get(0)?,
            session_id: r.get(1)?,
            seq: r.get(2)?,
            timestamp: r.get(3)?,
            role: r.get(4)?,
            event_type: r.get(5)?,
            content: r.get(6)?,
            tool_name: r.get(7)?,
            is_error: r.get::<_, i64>(8)? != 0,
        })
    })?;
    let mut out = Vec::new();
    for row in rows {
        out.push(row?);
    }
    Ok(out)
}

pub fn load_session_tc_errors(
    conn: &Connection,
    session_id: &str,
) -> Result<BTreeMap<i64, bool>, anyhow::Error> {
    let mut stmt = conn
        .prepare("SELECT event_seq, COALESCE(is_error,0) FROM tool_calls WHERE session_id = ?1")?;
    let rows = stmt.query_map(params![session_id], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)? != 0))
    })?;
    let mut map = BTreeMap::new();
    for row in rows {
        let (seq, is_err) = row?;
        map.insert(seq, is_err);
    }
    Ok(map)
}

// ---------------------------------------------------------------------------
// Text/path helpers
// ---------------------------------------------------------------------------

pub fn collapse_whitespace(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    const ELLIPSIS: &str = "...";
    let ellipsis_len = ELLIPSIS.chars().count();
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    if max_chars <= ellipsis_len {
        return text.chars().take(max_chars).collect();
    }
    let head: String = text.chars().take(max_chars - ellipsis_len).collect();
    let head = match head.rfind(char::is_whitespace) {
        Some(idx) => {
            let candidate = head[..idx].trim_end();
            if candidate.is_empty() {
                head
            } else {
                candidate.to_string()
            }
        }
        None => head,
    };
    let mut out = head;
    out.push_str(ELLIPSIS);
    out
}

fn decode_html_entities(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&")
}

fn strip_tag_block_ci(input: &str, open_prefix: &str, close_tag: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(start) = lower.find(open_prefix) else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        let lower_after = &lower[start..];
        let Some(gt_rel) = lower_after.find('>') else {
            break;
        };
        let content_start = start + gt_rel + 1;
        let search_lower = rest[content_start..].to_ascii_lowercase();
        if let Some(close_rel) = search_lower.find(close_tag) {
            let end = content_start + close_rel + close_tag.len();
            rest = &rest[end..];
        } else {
            rest = &rest[content_start..];
        }
    }
    out
}

fn strip_prompt_file_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < text.len() {
        if text.as_bytes()[i] == b'<' {
            let rest_lower = text[i..].to_ascii_lowercase();
            let is_close = rest_lower.starts_with("</file>") || rest_lower.starts_with("</file ");
            let is_open = rest_lower.starts_with("<file ")
                || rest_lower.starts_with("<file>")
                || rest_lower.starts_with("<file\t")
                || rest_lower.starts_with("<file\n");
            if is_close || is_open {
                if let Some(rel_end) = rest_lower.find('>') {
                    i += rel_end + 1;
                    continue;
                }
            }
        }
        let ch = text[i..].chars().next().unwrap_or_default();
        if ch == '\0' {
            break;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn clean_user_text(raw: &str) -> String {
    let without_reminders = strip_tag_block_ci(raw, "<system-reminder", "</system-reminder>");
    let without_env = strip_tag_block_ci(
        &without_reminders,
        "<environment_context",
        "</environment_context>",
    );
    let without_file_tags = strip_prompt_file_tags(&without_env);
    collapse_whitespace(&decode_html_entities(&without_file_tags))
}

fn to_repo_relative_path(raw: &str, root_path: &str) -> String {
    let mut normalized = crate::wsl::like_root(&raw.trim().replace('\\', "/"), root_path);
    if let Some(rest) = normalized.strip_prefix("//?/") {
        normalized = rest.to_string();
    }
    let root_norm = root_path.trim().replace('\\', "/");
    let root_norm = root_norm.strip_prefix("//?/").unwrap_or(&root_norm);
    let root_trim = root_norm.trim_end_matches('/');
    if root_trim.is_empty() {
        return normalized.trim_start_matches("./").to_string();
    }
    let lower = normalized.to_ascii_lowercase();
    let root_lower = root_trim.to_ascii_lowercase();
    if lower == root_lower {
        return ".".to_string();
    }
    let prefix = format!("{root_lower}/");
    if lower.starts_with(&prefix) {
        let rel: String = normalized
            .chars()
            .skip(root_trim.chars().count() + 1)
            .collect();
        return rel.trim_start_matches("./").to_string();
    }
    normalized.trim_start_matches("./").to_string()
}

/// Rewrite absolute paths under `root_path` (either slash style) to readable
/// repo-relative paths with `/` separators while preserving surrounding text.
pub fn normalize_repo_paths_in_text(text: &str, root_path: &str) -> String {
    let root_norm = root_path.trim().replace('\\', "/");
    let root_norm = root_norm.strip_prefix("//?/").unwrap_or(&root_norm);
    let root_trim = root_norm.trim_end_matches('/');
    if root_trim.is_empty() || text.is_empty() {
        return text.to_string();
    }
    // An agent in WSL writes the project folder as a Linux path.
    let linux = crate::wsl::linux_path(root_trim).filter(|linux| text.contains(linux.as_str()));
    let text = &match linux {
        Some(linux) => normalize_repo_paths_in_text(text, &linux),
        None => text.to_string(),
    };
    let root_slash = root_trim.to_ascii_lowercase();
    let root_backslash = root_slash.replace('/', "\\");
    let lower = text.to_ascii_lowercase();
    let root_len = root_trim.len();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < text.len() {
        let rest_lower = &lower[i..];
        let matched = if rest_lower.starts_with(&root_slash) {
            true
        } else {
            rest_lower.starts_with(&root_backslash)
        };
        if matched {
            let after = i + root_len;
            let prev_ok = i == 0 || {
                let prev = text[..i].chars().next_back().unwrap_or(' ');
                !(prev.is_ascii_alphanumeric() || matches!(prev, '_' | '-' | '.'))
            };
            let next_char = text[after..].chars().next();
            let after_ok = match next_char {
                None => true,
                Some(c) => {
                    c == '/'
                        || c == '\\'
                        || c.is_whitespace()
                        || matches!(
                            c,
                            '"' | '\'' | '`' | ')' | ']' | '}' | ',' | ';' | ':' | '.'
                        )
                }
            };
            if prev_ok && after_ok {
                let mut cursor = after;
                if text[cursor..].starts_with('/') || text[cursor..].starts_with('\\') {
                    cursor += 1;
                }
                let token_start = cursor;
                while cursor < text.len() {
                    let c = text[cursor..].chars().next().unwrap_or(' ');
                    if c.is_whitespace()
                        || matches!(
                            c,
                            '"' | '\'' | '`' | '<' | '>' | '|' | ';' | ',' | ')' | ']' | '}'
                        )
                    {
                        break;
                    }
                    cursor += c.len_utf8();
                }
                let token = text[token_start..cursor].replace('\\', "/");
                if token.is_empty() {
                    out.push('.');
                } else {
                    out.push_str(&token);
                }
                i = cursor;
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap_or_default();
        if ch == '\0' {
            break;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn memory_path_placeholder(index: usize) -> String {
    format!("\u{E000}MEMORYPATH{index}\u{E001}")
}

fn mask_local_paths(text: &str) -> (String, Vec<String>) {
    let lower = text.to_ascii_lowercase();
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut originals: Vec<String> = Vec::new();
    let mut i = 0usize;
    let unix_prefixes = [
        "/users/",
        "/home/",
        "/root/",
        "/var/",
        "/tmp/",
        "/opt/",
        "/etc/",
        "/mnt/",
        "/private/",
        "/volumes/",
        "/workspace/",
        "/srv/",
    ];
    let is_delimiter = |c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '`' | '<' | '>' | '|' | ';' | ',' | ')' | ']' | '}'
            )
    };
    while i < text.len() {
        let b = bytes[i];
        let prev = text[..i].chars().next_back().unwrap_or(' ');
        let boundary = i == 0 || !(prev.is_ascii_alphanumeric() || matches!(prev, '_' | '-' | '.'));
        let mut_end = |start: usize, include_extra: bool| -> usize {
            let mut end = start;
            while end < text.len() {
                let c = text[end..].chars().next().unwrap_or(' ');
                if is_delimiter(c) || (include_extra && matches!(c, '(' | '[')) {
                    break;
                }
                end += c.len_utf8();
            }
            end
        };
        let mut matched_len: Option<usize> = None;
        if boundary
            && b.is_ascii_alphabetic()
            && i + 2 < bytes.len()
            && bytes[i + 1] == b':'
            && (bytes[i + 2] == b'\\' || bytes[i + 2] == b'/')
        {
            let end = mut_end(i + 3, false);
            matched_len = Some(end - i);
        } else if boundary && b == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
            let end = mut_end(i + 2, false);
            if end > i + 4 {
                matched_len = Some(end - i);
            }
        } else if boundary
            && b == b'~'
            && i + 1 < bytes.len()
            && (bytes[i + 1] == b'/' || bytes[i + 1] == b'\\')
        {
            let end = mut_end(i + 2, false);
            matched_len = Some(end - i);
        } else if boundary && b == b'/' {
            let rest_lower = &lower[i..];
            if unix_prefixes.iter().any(|p| rest_lower.starts_with(p)) {
                let end = mut_end(i + 1, false);
                matched_len = Some(end - i);
            }
        } else if boundary && lower[i..].starts_with("git@") {
            let end = mut_end(i + 4, true);
            if end > i + 4 {
                matched_len = Some(end - i);
            }
        }
        if let Some(len) = matched_len {
            let original = text[i..i + len].to_string();
            let index = originals.len();
            out.push_str(&memory_path_placeholder(index));
            originals.push(original);
            i += len;
            continue;
        }
        let ch = text[i..].chars().next().unwrap_or_default();
        if ch == '\0' {
            break;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    (out, originals)
}

/// Local redactor: redacts secrets, emails, URLs and credentials while keeping
/// local paths readable so machine-local prerequisites remain usable.
pub struct LocalMemoryRedactor {
    inner: Redactor,
    root_path: String,
}

impl LocalMemoryRedactor {
    pub fn new(root_path: &str) -> Self {
        Self {
            inner: Redactor::new(RedactionPolicy::default()),
            root_path: root_path.to_string(),
        }
    }

    pub fn redact(&mut self, text: &str) -> String {
        let normalized = normalize_repo_paths_in_text(text, &self.root_path);
        let (masked, originals) = mask_local_paths(&normalized);
        let mut redacted = self.inner.redact(&masked);
        for (index, original) in originals.into_iter().enumerate() {
            redacted = redacted.replace(&memory_path_placeholder(index), &original);
        }
        redacted
    }
}

// ---------------------------------------------------------------------------
// Command parsing, filtering, and classification
// ---------------------------------------------------------------------------

fn is_shell_tool(tool: &str) -> bool {
    let t = tool.to_ascii_lowercase();
    t.contains("bash")
        || t.contains("shell")
        || t.contains("exec")
        || t.contains("terminal")
        || t.contains("command")
        || t.contains("powershell")
        || t.contains("cmd")
}

fn is_read_tool(tool: &str) -> bool {
    let t = tool.to_ascii_lowercase();
    t.contains("read")
        || t.contains("view_file")
        || t.contains("open_file")
        || t == "cat"
        || t == "view"
        || t == "get_file"
}

fn is_edit_tool(tool: &str) -> bool {
    let t = tool.to_ascii_lowercase();
    t.contains("edit")
        || t.contains("write")
        || t.contains("patch")
        || t.contains("replace")
        || t.contains("create_file")
        || t.contains("apply_patch")
        || t == "notebookedit"
}

fn parse_json(content: &str) -> Option<Value> {
    serde_json::from_str::<Value>(content.trim()).ok()
}

fn value_string(v: &Value, keys: &[&str]) -> Option<String> {
    let obj = v.as_object()?;
    for key in keys {
        if let Some(val) = obj.get(*key) {
            if let Some(s) = val.as_str() {
                if !s.trim().is_empty() {
                    return Some(s.trim().to_string());
                }
            }
        }
    }
    None
}

fn extract_command(content: &str) -> Option<String> {
    if let Some(v) = parse_json(content) {
        if let Some(cmd) = value_string(
            &v,
            &["command", "cmd", "script", "command_line", "shell_command"],
        ) {
            return Some(cmd);
        }
        if let Some(arr) = v.get("args").and_then(|a| a.as_array()) {
            let joined = arr
                .iter()
                .filter_map(|x| x.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            if !joined.trim().is_empty() {
                return Some(joined.trim().to_string());
            }
        }
        if let Some(args) = v.get("args").and_then(|a| a.as_str()) {
            if !args.trim().is_empty() {
                return Some(args.trim().to_string());
            }
        }
        return None;
    }
    let first_line = content.lines().next().unwrap_or("").trim();
    if first_line.is_empty() || first_line.chars().count() > 1000 {
        return None;
    }
    Some(first_line.to_string())
}

fn extract_file_path(content: &str, project_root: &str) -> Option<String> {
    let raw = if let Some(v) = parse_json(content) {
        value_string(
            &v,
            &[
                "file_path",
                "filePath",
                "path",
                "file",
                "filename",
                "target_file",
                "absolute_path",
            ],
        )?
    } else {
        let first_line = content.lines().next().unwrap_or("").trim();
        if first_line.is_empty()
            || first_line.chars().count() > 500
            || first_line.contains(char::is_whitespace)
        {
            return None;
        }
        first_line.to_string()
    };
    let display = to_repo_relative_path(&raw, project_root);
    let trimmed = display.trim().trim_start_matches("./");
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed.starts_with("../")
        || super::schema::is_absolute_or_machine_path(trimmed)
    {
        return None;
    }
    Some(trimmed.replace('\\', "/"))
}

fn shell_segments(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut chars = cmd.chars().peekable();
    let flush = |current: &mut String, out: &mut Vec<String>| {
        let trimmed = current.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
        current.clear();
    };
    while let Some(c) = chars.next() {
        match c {
            ';' | '\n' => flush(&mut current, &mut out),
            '&' => {
                if chars.peek() == Some(&'&') {
                    chars.next();
                    flush(&mut current, &mut out);
                } else {
                    current.push(c);
                }
            }
            '|' => {
                if chars.peek() == Some(&'|') {
                    chars.next();
                }
                flush(&mut current, &mut out);
            }
            _ => current.push(c),
        }
    }
    flush(&mut current, &mut out);
    out
}

fn executable_name(cleaned: &str) -> String {
    let first = cleaned
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_matches(|c| c == '"' || c == '\'');
    let lower = first.to_ascii_lowercase();
    let base = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
    base.trim_end_matches(".exe")
        .trim_end_matches(".cmd")
        .trim_end_matches(".bat")
        .to_string()
}

pub fn is_destructive_command(cmd: &str) -> bool {
    let lower = cmd.to_ascii_lowercase();
    if lower.contains("rm -rf")
        || lower.contains("rm -fr")
        || lower.contains("rm -r -f")
        || lower.contains("git reset --hard")
        || lower.contains("del /f /s")
        || lower.contains("del /s /f")
        || lower.contains("rd /s /q")
        || lower.contains("rmdir /s /q")
        || lower.contains("format c:")
        || lower.contains("format d:")
    {
        return true;
    }
    for segment in shell_segments(cmd) {
        let exe = executable_name(&segment);
        if exe == "format" || exe == "mkfs" || exe == "diskpart" {
            return true;
        }
    }
    false
}

pub fn is_temp_path_only_command(cmd: &str) -> bool {
    let lower = cmd.to_ascii_lowercase();
    let has_temp = lower.contains("/tmp/")
        || lower.contains("/temp/")
        || lower.contains("\\temp\\")
        || lower.contains("\\tmp\\")
        || lower.contains("appdata\\local\\temp")
        || lower.contains("appdata/local/temp")
        || lower.contains("$env:temp")
        || lower.contains("$env:tmp")
        || lower.contains("%temp%")
        || lower.contains("$tmp");
    if !has_temp {
        return false;
    }
    let project_tokens = [
        "cargo", "rustc", "npm", "pnpm", "yarn", "bun", "pytest", "python", "python3", "pip", "uv",
        "poetry", "go", "dotnet", "mvn", "gradle", "cmake", "make", "just", "tsc", "eslint",
        "ruff", "mypy", "vcvars", "sqlite3", "node", "git", "cl", "msbuild",
    ];
    let tokens: Vec<String> = lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|t| !t.is_empty())
        .map(str::to_string)
        .collect();
    !tokens.iter().any(|t| project_tokens.contains(&t.as_str()))
}

pub fn classify_command_kind(cmd: &str) -> KnowledgeKind {
    let lower = cmd.to_ascii_lowercase();
    let has = |needle: &str| lower.contains(needle);
    if has("cargo test")
        || has("cargo nextest")
        || has("pytest")
        || has("py.test")
        || has("npm test")
        || has("npm run test")
        || has("pnpm test")
        || has("yarn test")
        || has("bun test")
        || has("vitest")
        || has("jest")
        || has("mocha")
        || has("go test")
        || has("dotnet test")
        || has("mvn test")
        || has("gradle test")
        || has("gradlew test")
        || has("ctest")
        || has("make test")
        || has("just test")
        || has("rspec")
        || has("playwright test")
        || has("cypress run")
        || has("unittest")
    {
        return KnowledgeKind::TestCommand;
    }
    if has("cargo build")
        || has("npm run build")
        || has("pnpm build")
        || has("yarn build")
        || has("bun run build")
        || has("go build")
        || has("dotnet build")
        || has("mvn package")
        || has("mvn verify")
        || has("gradle build")
        || has("gradlew build")
        || has("cmake --build")
        || has("make build")
        || has("just build")
    {
        return KnowledgeKind::BuildCommand;
    }
    if has("cargo clippy")
        || has("cargo fmt")
        || has("eslint")
        || has("ruff")
        || has("mypy")
        || has("flake8")
        || has("npm run lint")
        || has("pnpm lint")
        || has("yarn lint")
        || has("npm run typecheck")
        || has("npm run type-check")
        || has("tsc")
        || has("gofmt")
        || has("go vet")
        || has("dotnet format")
    {
        return KnowledgeKind::LintCommand;
    }
    if has("pip install")
        || has("pip3 install")
        || has("npm install")
        || has("npm ci")
        || has("cargo install")
        || has("apt install")
        || has("apt-get install")
        || has("brew install")
        || has("rustup ")
        || has("vcvars")
        || has("conda activate")
        || has("nvm use")
    {
        return KnowledgeKind::SetupPrerequisite;
    }
    KnowledgeKind::VerificationRecipe
}

fn contains_word(lower: &str, family: &str) -> bool {
    lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|token| token == family)
}

pub fn command_family(cmd: &str) -> Option<String> {
    let lower = cmd.to_ascii_lowercase();
    let families = [
        "cargo", "rustc", "npm", "pnpm", "yarn", "bun", "pytest", "python", "python3", "pip", "uv",
        "poetry", "conda", "go", "dotnet", "mvn", "gradle", "cmake", "make", "just", "sqlite3",
        "sqlite", "node", "tsc", "eslint", "ruff", "mypy", "git", "chmod", "icacls", "rustup",
        "nvm", "brew", "apt", "msbuild", "cl",
    ];
    for family in families {
        if contains_word(&lower, family) {
            return Some(family.to_string());
        }
    }
    None
}

fn tool_family_from_name(tool: &str) -> Option<String> {
    let t = tool.to_ascii_lowercase();
    if t.contains("python") {
        Some("python".to_string())
    } else if t.contains("sqlite") {
        Some("sqlite".to_string())
    } else if t.contains("node") || t.contains("javascript") {
        Some("node".to_string())
    } else {
        None
    }
}

fn extract_relevant_paths(text: &str, project_root: &str) -> Vec<String> {
    let normalized = normalize_repo_paths_in_text(text, project_root);
    let known_exts = [
        "toml", "json", "rs", "py", "js", "ts", "tsx", "jsx", "md", "sql", "lock", "yaml", "yml",
        "bat", "cmd", "sh", "ps1", "go", "java", "cs", "cpp", "c", "h", "gradle", "xml", "txt",
        "cfg", "ini", "mod", "sum",
    ];
    let mut out: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for raw_token in normalized.split_whitespace() {
        let mut token = raw_token
            .trim_matches(|c: char| {
                matches!(
                    c,
                    '"' | '\''
                        | '`'
                        | '('
                        | ')'
                        | '['
                        | ']'
                        | '{'
                        | '}'
                        | ','
                        | ';'
                        | ':'
                        | '<'
                        | '>'
                )
            })
            .to_string();
        if token.is_empty() {
            continue;
        }
        if let Some((left, right)) = token.split_once('=') {
            if left.starts_with('-') || !left.is_empty() {
                token = right
                    .trim_matches(|c: char| matches!(c, '"' | '\''))
                    .to_string();
            }
        }
        let token = token.trim_end_matches(['.', ',', ';', ':']);
        if token.is_empty()
            || token.len() > 240
            || token.starts_with('-')
            || token.contains("://")
            || token.contains('$')
            || token.contains('%')
            || token.contains('*')
            || token.contains('?')
            || token.contains('<')
            || token.contains('>')
        {
            continue;
        }
        let mut path = token.replace('\\', "/");
        while path.contains("//") {
            path = path.replace("//", "/");
        }
        let path = path.trim_start_matches("./").to_string();
        if path.is_empty()
            || path == "."
            || path == ".."
            || path.starts_with("../")
            || super::schema::is_absolute_or_machine_path(&path)
        {
            continue;
        }
        let lower = path.to_ascii_lowercase();
        if lower.contains("/tmp/") || lower.contains("/temp/") || lower.starts_with("tmp/") {
            continue;
        }
        let has_separator = path.contains('/');
        let has_known_ext = path
            .rsplit('/')
            .next()
            .and_then(|name| name.rsplit_once('.'))
            .map(|(stem, ext)| {
                !stem.is_empty() && known_exts.contains(&ext.to_ascii_lowercase().as_str())
            })
            .unwrap_or(false);
        if !has_separator && !has_known_ext {
            continue;
        }
        let key = lower;
        if seen.insert(key) {
            out.push(path);
            if out.len() >= 12 {
                break;
            }
        }
    }
    out
}

pub fn infer_environment_scope(text: &str) -> EnvironmentScope {
    let lower = text.to_ascii_lowercase();
    if lower.contains("vcvars")
        || lower.contains("visual studio")
        || lower.contains("program files")
        || lower.contains("cmd /c")
        || lower.contains("cmd.exe")
        || lower.contains("powershell")
        || lower.contains("pwsh")
        || lower.contains(".bat")
        || lower.contains(".cmd")
        || lower.contains("\\windows\\")
    {
        return EnvironmentScope::Windows;
    }
    if lower.contains("brew ") || lower.contains("/opt/homebrew") || lower.contains("macos") {
        return EnvironmentScope::Macos;
    }
    if lower.contains("/etc/")
        || lower.contains("/usr/")
        || lower.contains("apt ")
        || lower.contains("apt-get ")
        || lower.contains("systemctl")
        || lower.contains("yum ")
        || lower.contains("dnf ")
    {
        return EnvironmentScope::Linux;
    }
    if lower.contains("\\users\\")
        || lower.contains("/users/")
        || lower.contains("/home/")
        || lower.contains("~/")
        || lower.contains("appdata")
    {
        return EnvironmentScope::MachineLocal;
    }
    EnvironmentScope::Project
}

fn find_token_containing(text: &str, needle_lower: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    let pos = lower.find(needle_lower)?;
    let before = &text[..pos];
    let quote_pos = before.rfind(['"', '\'']);
    if let Some(q_idx) = quote_pos {
        let q = before[q_idx..].chars().next().unwrap_or('"');
        let inner = &text[q_idx + q.len_utf8()..pos];
        if !inner.contains(q) {
            if let Some(rel_close) = text[pos..].find(q) {
                let close = pos + rel_close;
                let prefix = before[..q_idx].trim_end().to_ascii_lowercase();
                if prefix.ends_with("call") {
                    return Some(format!("call {}", &text[q_idx..=close]));
                }
                return Some(text[q_idx..=close].to_string());
            }
        }
    }
    let mut start = pos;
    while start > 0 {
        let ch = text[..start].chars().next_back().unwrap_or(' ');
        if ch.is_whitespace() || matches!(ch, ';' | '&' | '|' | '(' | ')') {
            break;
        }
        start -= ch.len_utf8();
    }
    let mut end = pos;
    while end < text.len() {
        let ch = text[end..].chars().next().unwrap_or(' ');
        if ch.is_whitespace() || matches!(ch, ';' | '&' | '|' | '(' | ')') {
            break;
        }
        end += ch.len_utf8();
    }
    let token = &text[start..end];
    let prefix = text[..start].trim_end().to_ascii_lowercase();
    if prefix.ends_with("call") {
        Some(format!("call {token}"))
    } else {
        Some(token.to_string())
    }
}

fn extract_prerequisites(cmd: &str) -> Vec<PrerequisiteCandidate> {
    let lower = cmd.to_ascii_lowercase();
    let mut out: Vec<PrerequisiteCandidate> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut push = |kind: KnowledgeKind,
                    display: String,
                    scope: EnvironmentScope,
                    out: &mut Vec<PrerequisiteCandidate>| {
        let display = collapse_whitespace(&display);
        if display.is_empty() {
            return;
        }
        let key = display.to_ascii_lowercase();
        if seen.insert(key) {
            out.push(PrerequisiteCandidate {
                kind,
                display_content: display,
                environment_scope: scope,
            });
        }
    };
    if lower.contains("vcvars") {
        if let Some(token) = find_token_containing(cmd, "vcvars") {
            let display = if token.to_ascii_lowercase().contains("vcvars") {
                token
            } else {
                "vcvars".to_string()
            };
            push(
                KnowledgeKind::EnvironmentRequirement,
                display,
                EnvironmentScope::Windows,
                &mut out,
            );
        }
    }
    for marker in [".bat", ".cmd"] {
        if lower.contains(marker) {
            if let Some(token) = find_token_containing(cmd, marker) {
                if !token.to_ascii_lowercase().contains("vcvars") {
                    push(
                        KnowledgeKind::SetupPrerequisite,
                        token,
                        EnvironmentScope::Windows,
                        &mut out,
                    );
                }
            }
        }
    }
    if lower.contains("conda activate") {
        if let Some(pos) = lower.find("conda activate") {
            let rest = &cmd[pos..];
            let end = rest
                .find("&&")
                .or_else(|| rest.find(';'))
                .or_else(|| rest.find('\n'))
                .unwrap_or(rest.len());
            let display = rest[..end].trim().to_string();
            push(
                KnowledgeKind::SetupPrerequisite,
                display,
                EnvironmentScope::MachineLocal,
                &mut out,
            );
        }
    }
    if lower.contains("activate") && (lower.contains("venv") || lower.contains("virtualenv")) {
        if let Some(token) = find_token_containing(cmd, "activate") {
            let display = if cmd.to_ascii_lowercase().contains("source ") {
                let token = token.trim_start_matches("source ").trim();
                format!("source {token}")
            } else {
                token
            };
            let scope = if display.to_ascii_lowercase().contains("\\scripts\\") {
                EnvironmentScope::Windows
            } else {
                EnvironmentScope::Project
            };
            push(KnowledgeKind::SetupPrerequisite, display, scope, &mut out);
        }
    }
    out
}

fn shell_result_indicates_failure(content: &str) -> bool {
    let lower = content.to_ascii_lowercase();
    if lower.contains("non-zero exit") || lower.contains("nonzero exit") {
        return true;
    }
    if lower.contains("returned non-zero") {
        return true;
    }
    if lower.contains("modulenotfounderror")
        || lower.contains("no module named")
        || lower.contains("sqlite_open_read_only")
        || lower.contains("eperm")
        || lower.contains("permission denied")
        || lower.contains("command not found")
        || lower.contains("not recognized as an internal")
        || (lower.contains("linker") && lower.contains("not found"))
        || (lower.contains("link.exe") && lower.contains("not found"))
    {
        return true;
    }
    for line in lower.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("error:")
            || trimmed.starts_with("error[")
            || trimmed.starts_with("fatal:")
            || trimmed.starts_with("traceback (most recent call last)")
            || trimmed.starts_with("assertionerror")
        {
            return true;
        }
    }
    for marker in [
        "exit code",
        "exited with code",
        "exit status",
        "exit_code",
        "exitcode",
    ] {
        let mut rest = lower.as_str();
        while let Some(pos) = rest.find(marker) {
            let tail = rest[pos + marker.len()..].trim_start_matches([' ', '=', ':']);
            let digits: String = tail.chars().take_while(|c| c.is_ascii_digit()).collect();
            if matches!(digits.parse::<i32>(), Ok(code) if code != 0) {
                return true;
            }
            rest = &rest[pos + marker.len()..];
        }
    }
    false
}

pub fn classify_outcome(
    tu_is_error: bool,
    result_event_id: Option<i64>,
    result_content: Option<&str>,
) -> CommandOutcome {
    if tu_is_error {
        return CommandOutcome::ConfirmedFailure;
    }
    if result_event_id.is_some() {
        if result_content
            .map(shell_result_indicates_failure)
            .unwrap_or(false)
        {
            return CommandOutcome::ConfirmedFailure;
        }
        return CommandOutcome::ConfirmedSuccess;
    }
    CommandOutcome::OutcomeUnavailable
}

// ---------------------------------------------------------------------------
// Failure signatures and preference classification
// ---------------------------------------------------------------------------

pub fn normalize_failure_signature(content: &str) -> Option<String> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("link.exe")
        && (lower.contains("not found")
            || lower.contains("cannot open")
            || lower.contains("failed")
            || lower.contains("linker"))
    {
        return Some("linker 'link.exe' not found".to_string());
    }
    if lower.contains("sqlite_open_read_only") {
        return Some("SQLITE_OPEN_READ_ONLY".to_string());
    }
    if lower.contains("eperm") {
        return Some("EPERM".to_string());
    }
    if lower.contains("modulenotfounderror") || lower.contains("no module named") {
        return Some("ModuleNotFoundError".to_string());
    }
    if lower.contains("permission denied")
        || lower.contains("eacces")
        || lower.contains("access is denied")
        || lower.contains("operation not permitted")
    {
        return Some("Permission denied".to_string());
    }
    if lower.contains("command not found")
        || lower.contains("not recognized as the name")
        || lower.contains("is not recognized as an internal")
    {
        return Some("Command not found".to_string());
    }
    let line = trimmed
        .lines()
        .find(|l| {
            let ll = l.to_ascii_lowercase();
            ll.contains("error")
                || ll.contains("failed")
                || ll.contains("failure")
                || ll.contains("exception")
                || ll.contains("fatal")
        })
        .unwrap_or_else(|| trimmed.lines().next().unwrap_or(trimmed));
    let normalized = collapse_whitespace(line).to_lowercase();
    if normalized.is_empty() {
        None
    } else {
        Some(truncate_chars(&normalized, 120))
    }
}

pub fn significant_tokens(text: &str) -> BTreeSet<String> {
    let stopwords: BTreeSet<&str> = [
        "a", "an", "and", "are", "as", "at", "be", "by", "did", "do", "does", "error", "failed",
        "failure", "for", "found", "from", "if", "in", "instead", "is", "it", "keep", "must",
        "never", "no", "not", "of", "on", "only", "or", "please", "prefer", "should", "that",
        "the", "then", "this", "to", "use", "using", "when", "with", "always", "avoid", "don",
        "dont",
    ]
    .into_iter()
    .collect();
    text.to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .map(str::trim)
        .filter(|t| t.len() >= 2 && !stopwords.contains(*t))
        .map(str::to_string)
        .collect()
}

fn classify_user_knowledge(text: &str) -> Option<KnowledgeKind> {
    if text.chars().count() < 8 {
        return None;
    }
    let lower = text.to_lowercase();
    if lower.contains("```") || lower.contains("diff --git") || lower.lines().count() > 30 {
        return None;
    }
    let preference_cues = [
        "prefer",
        "from now on",
        "remember",
        "instead",
        "i want",
        "i like",
        "default to",
        "always use",
        "never use",
        "don't use",
        "do not use",
        "always ",
        "never ",
    ];
    let constraint_cues = [
        "must not",
        "must ",
        "no new",
        "architectural",
        "constraint",
        "preserve",
        "do not add",
        "don't add",
        "do not modify",
        "don't modify",
        "do not edit",
        "don't edit",
        "do not remove",
        "don't remove",
        "should not",
        "without ",
        "do not ",
        "don't ",
        "only ",
        "keep ",
    ];
    if preference_cues.iter().any(|cue| lower.contains(cue)) {
        return Some(KnowledgeKind::UserPreference);
    }
    if constraint_cues.iter().any(|cue| lower.contains(cue)) {
        return Some(KnowledgeKind::ArchitecturalConstraint);
    }
    None
}

pub fn is_compatible_resolution(failure: &FailureObs, success: &SuccessObs) -> bool {
    let sig = failure.signature.to_lowercase();
    let cmd = success.command_display.to_lowercase();
    let fam = success.command_family.as_deref();
    if let (Some(a), Some(b)) = (failure.failed_family.as_deref(), fam) {
        if a == b {
            return true;
        }
    }
    if sig.contains("link.exe") || sig.contains("linker") {
        if matches!(
            fam,
            Some(
                "cargo" | "rustc" | "cl" | "cmake" | "msbuild" | "dotnet" | "gcc" | "clang" | "cc"
            )
        ) {
            return true;
        }
        if cmd.contains("vcvars") || cmd.contains("link.exe") {
            return true;
        }
        return false;
    }
    if sig.contains("modulenotfounderror") || sig.contains("no module named") {
        if matches!(
            fam,
            Some("pip" | "python" | "pytest" | "uv" | "poetry" | "conda")
        ) {
            return true;
        }
        if cmd.contains("pip install")
            || cmd.contains("pip3 install")
            || cmd.contains("uv add")
            || cmd.contains("cargo add")
            || cmd.contains("npm install")
        {
            return true;
        }
        return false;
    }
    if sig.contains("sqlite_open_read_only") {
        if cmd.contains("sqlite")
            || matches!(fam, Some("sqlite3" | "sqlite" | "python"))
            || cmd.contains("chmod")
            || cmd.contains("icacls")
            || cmd.contains("attrib")
        {
            return true;
        }
        return false;
    }
    if sig.contains("eperm") || sig.contains("permission denied") {
        if cmd.contains("chmod")
            || cmd.contains("icacls")
            || cmd.contains("attrib")
            || cmd.contains("takeown")
            || cmd.contains("sudo")
        {
            return true;
        }
        return false;
    }
    if sig.contains("command not found") {
        if cmd.contains("install")
            || cmd.contains("vcvars")
            || cmd.contains("rustup")
            || cmd.contains("nvm")
            || cmd.contains("brew")
            || cmd.contains("apt")
        {
            return true;
        }
        return false;
    }
    let sig_tokens = significant_tokens(&sig);
    let cmd_tokens = significant_tokens(&cmd);
    !sig_tokens.is_empty() && sig_tokens.iter().any(|t| cmd_tokens.contains(t))
}

pub fn build_resolution_candidates(
    failure: &FailureObs,
    success: &SuccessObs,
) -> Vec<KnowledgeCandidate> {
    let sig_key = collapse_whitespace(&failure.signature).to_lowercase();
    let normalized_content = format!("resolution:{} => {}", sig_key, success.command_normalized);
    let display_content = format!(
        "After {}: {}",
        failure.signature_display, success.command_display
    );
    let mut relevant_paths: Vec<String> = failure.relevant_paths.clone();
    for p in &success.relevant_paths {
        if !relevant_paths.iter().any(|existing| existing == p) {
            relevant_paths.push(p.clone());
        }
    }
    let failure_evidence = EvidenceCandidate {
        session_id: failure.session_id.clone(),
        event_id: failure.event_id,
        role: "tool_result".to_string(),
        observed_at: failure.observed_at.clone(),
        snippet: failure.snippet.clone(),
        outcome: CommandOutcome::ConfirmedFailure.as_str().to_string(),
    };
    let success_evidence = EvidenceCandidate {
        session_id: success.session_id.clone(),
        event_id: success.event_id,
        role: "tool_use".to_string(),
        observed_at: success.observed_at.clone(),
        snippet: success.snippet.clone(),
        outcome: CommandOutcome::ConfirmedSuccess.as_str().to_string(),
    };
    vec![
        KnowledgeCandidate {
            kind: KnowledgeKind::TroubleshootingResolution,
            normalized_content: normalized_content.clone(),
            display_content: display_content.clone(),
            relevant_paths: relevant_paths.clone(),
            environment_scope: success.environment_scope,
            desired_freshness: FreshnessState::Observed,
            desired_confidence: Confidence::Low,
            allow_unconfirmed: true,
            evidence: failure_evidence,
        },
        KnowledgeCandidate {
            kind: KnowledgeKind::TroubleshootingResolution,
            normalized_content,
            display_content,
            relevant_paths,
            environment_scope: success.environment_scope,
            desired_freshness: FreshnessState::Confirmed,
            desired_confidence: Confidence::Medium,
            allow_unconfirmed: true,
            evidence: success_evidence,
        },
    ]
}

// ---------------------------------------------------------------------------
// Tool use pairing and session extraction
// ---------------------------------------------------------------------------

fn build_tool_uses(
    events: &[EventRow],
    session_id: &str,
    project_root: &str,
    tc_errors: &BTreeMap<i64, bool>,
) -> Vec<ToolUseInfo> {
    let mut out: Vec<ToolUseInfo> = Vec::new();
    let mut pending: Vec<usize> = Vec::new();
    for ev in events {
        if ev.event_type == "tool_use" {
            let tool_name = ev.tool_name.clone().unwrap_or_default();
            let command = extract_command(&ev.content);
            let file_path = extract_file_path(&ev.content, project_root);
            let is_shell = is_shell_tool(&tool_name);
            let tc_error = tc_errors.get(&ev.seq).copied().unwrap_or(false);
            out.push(ToolUseInfo {
                session_id: session_id.to_string(),
                event_id: ev.id,
                seq: ev.seq,
                timestamp: ev.timestamp.clone(),
                tool_name,
                content: ev.content.clone(),
                command,
                file_path,
                is_shell,
                is_error: ev.is_error || tc_error,
                result_event_id: None,
                result_content: None,
            });
            pending.push(out.len() - 1);
        } else if ev.event_type == "tool_result" && !pending.is_empty() {
            let pos = if let Some(tn) = ev
                .tool_name
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
            {
                pending
                    .iter()
                    .position(|&idx| out[idx].tool_name.eq_ignore_ascii_case(tn))
                    .unwrap_or(0)
            } else {
                0
            };
            let idx = pending.remove(pos);
            out[idx].result_event_id = Some(ev.id);
            out[idx].result_content = Some(ev.content.clone());
            if ev.is_error {
                out[idx].is_error = true;
            }
        }
    }
    out
}

fn is_entrypoint_path(path: &str) -> bool {
    let lower_path = path.to_ascii_lowercase();
    let base = lower_path
        .rsplit('/')
        .next()
        .unwrap_or(&lower_path)
        .to_string();
    if matches!(
        base.as_str(),
        "main.rs"
            | "lib.rs"
            | "server.rs"
            | "main.py"
            | "app.py"
            | "__main__.py"
            | "index.js"
            | "index.ts"
            | "index.tsx"
            | "main.ts"
            | "app.ts"
            | "main.go"
            | "program.cs"
    ) {
        return true;
    }
    let source_ext = lower_path
        .rsplit_once('.')
        .map(|(_, ext)| {
            matches!(
                ext,
                "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "go" | "java" | "cs" | "cpp" | "c"
            )
        })
        .unwrap_or(false);
    source_ext
        && (lower_path.starts_with("src/")
            || lower_path.starts_with("app/")
            || lower_path.starts_with("crates/")
            || lower_path.contains("/src/"))
}

pub fn extract_session(
    session: &SessionRow,
    events: &[EventRow],
    tc_errors: &BTreeMap<i64, bool>,
    project_root: &str,
) -> SessionExtraction {
    let mut redactor = LocalMemoryRedactor::new(project_root);
    let mut extraction = SessionExtraction::default();
    let inputs: Vec<ProvenanceInput<'_>> = events
        .iter()
        .map(|ev| ProvenanceInput {
            seq: ev.seq,
            role: &ev.role,
            event_type: &ev.event_type,
            content: &ev.content,
            timestamp: ev.timestamp.as_deref(),
            is_error: ev.is_error,
        })
        .collect();
    let classifications = classify_session(&session.source_name, &inputs);

    for (ev, cls) in events.iter().zip(classifications.iter()) {
        if ev.role != "user" || ev.event_type != "message" {
            continue;
        }
        if cls.provenance != "human" || cls.is_duplicate {
            continue;
        }
        let cleaned = clean_user_text(&ev.content);
        if cleaned.is_empty() {
            continue;
        }
        let Some(kind) = classify_user_knowledge(&cleaned) else {
            continue;
        };
        let display = truncate_chars(&redactor.redact(&cleaned), 500);
        let normalized = collapse_whitespace(&display).to_lowercase();
        if normalized.is_empty() {
            continue;
        }
        let observed_at = ev
            .timestamp
            .clone()
            .or_else(|| session.started_at.clone())
            .or_else(|| session.ended_at.clone());
        let relevant_paths = extract_relevant_paths(&cleaned, project_root);
        let environment_scope =
            infer_environment_scope(&normalize_repo_paths_in_text(&cleaned, project_root));
        extraction.candidates.push(KnowledgeCandidate {
            kind,
            normalized_content: normalized,
            display_content: display.clone(),
            relevant_paths,
            environment_scope,
            desired_freshness: FreshnessState::Confirmed,
            desired_confidence: Confidence::High,
            allow_unconfirmed: true,
            evidence: EvidenceCandidate {
                session_id: session.id.clone(),
                event_id: ev.id,
                role: "user".to_string(),
                observed_at,
                snippet: truncate_chars(&display, 240),
                outcome: "observed".to_string(),
            },
        });
    }

    let tool_uses = build_tool_uses(events, &session.id, project_root, tc_errors);
    for tu in tool_uses {
        let observed_at = tu
            .timestamp
            .clone()
            .or_else(|| session.started_at.clone())
            .or_else(|| session.ended_at.clone());
        if tu.is_shell {
            let Some(raw_cmd) = tu
                .command
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            if is_destructive_command(raw_cmd) || is_temp_path_only_command(raw_cmd) {
                continue;
            }
            let cmd_norm_paths = normalize_repo_paths_in_text(raw_cmd, project_root);
            let cmd_display_full = redactor.redact(&cmd_norm_paths);
            let cmd_display = truncate_chars(&cmd_display_full, 1000);
            let cmd_normalized = collapse_whitespace(&cmd_display_full).to_lowercase();
            let relevant_paths = extract_relevant_paths(raw_cmd, project_root);
            let environment_scope = infer_environment_scope(&cmd_norm_paths);
            let outcome = classify_outcome(
                tu.is_error,
                tu.result_event_id,
                tu.result_content.as_deref(),
            );
            let result_text = tu.result_content.as_deref().unwrap_or("");
            let failure_snippet =
                truncate_chars(&redactor.redact(&collapse_whitespace(result_text)), 240);
            let command_snippet = truncate_chars(&cmd_display_full, 240);
            let kind = classify_command_kind(raw_cmd);
            match outcome {
                CommandOutcome::ConfirmedSuccess => {
                    extraction.candidates.push(KnowledgeCandidate {
                        kind,
                        normalized_content: cmd_normalized.clone(),
                        display_content: cmd_display.clone(),
                        relevant_paths: relevant_paths.clone(),
                        environment_scope,
                        desired_freshness: FreshnessState::Confirmed,
                        desired_confidence: Confidence::Medium,
                        allow_unconfirmed: false,
                        evidence: EvidenceCandidate {
                            session_id: session.id.clone(),
                            event_id: tu.event_id,
                            role: "tool_use".to_string(),
                            observed_at: observed_at.clone(),
                            snippet: command_snippet.clone(),
                            outcome: outcome.as_str().to_string(),
                        },
                    });
                    for prereq in extract_prerequisites(&cmd_norm_paths) {
                        let display =
                            truncate_chars(&redactor.redact(&prereq.display_content), 500);
                        let normalized = collapse_whitespace(&display).to_lowercase();
                        if normalized.is_empty() {
                            continue;
                        }
                        extraction.candidates.push(KnowledgeCandidate {
                            kind: prereq.kind,
                            normalized_content: normalized,
                            display_content: display.clone(),
                            relevant_paths: Vec::new(),
                            environment_scope: prereq.environment_scope,
                            desired_freshness: FreshnessState::Confirmed,
                            desired_confidence: Confidence::Medium,
                            allow_unconfirmed: false,
                            evidence: EvidenceCandidate {
                                session_id: session.id.clone(),
                                event_id: tu.event_id,
                                role: "tool_use".to_string(),
                                observed_at: observed_at.clone(),
                                snippet: truncate_chars(&display, 240),
                                outcome: outcome.as_str().to_string(),
                            },
                        });
                    }
                    extraction.timeline.push(TimelineItem::Success(SuccessObs {
                        session_id: session.id.clone(),
                        event_id: tu.event_id,
                        seq: tu.seq,
                        observed_at,
                        command_display: cmd_display,
                        command_normalized: cmd_normalized,
                        command_family: command_family(raw_cmd),
                        relevant_paths,
                        environment_scope,
                        snippet: command_snippet,
                    }));
                }
                CommandOutcome::ConfirmedFailure => {
                    extraction.candidates.push(KnowledgeCandidate {
                        kind,
                        normalized_content: cmd_normalized.clone(),
                        display_content: cmd_display.clone(),
                        relevant_paths: relevant_paths.clone(),
                        environment_scope,
                        desired_freshness: FreshnessState::Uncertain,
                        desired_confidence: Confidence::Low,
                        allow_unconfirmed: false,
                        evidence: EvidenceCandidate {
                            session_id: session.id.clone(),
                            event_id: tu.event_id,
                            role: "tool_use".to_string(),
                            observed_at: observed_at.clone(),
                            snippet: failure_snippet.clone(),
                            outcome: outcome.as_str().to_string(),
                        },
                    });
                    let raw_signature = normalize_failure_signature(result_text)
                        .unwrap_or_else(|| "Command failed".to_string());
                    let sig_display = redactor.redact(&raw_signature);
                    let sig_norm = collapse_whitespace(&sig_display).to_lowercase();
                    let failed_desired = if raw_signature == "Command failed" {
                        FreshnessState::Uncertain
                    } else {
                        FreshnessState::Observed
                    };
                    extraction.candidates.push(KnowledgeCandidate {
                        kind: KnowledgeKind::TroubleshootingResolution,
                        normalized_content: format!(
                            "failed_approach:{} => {}",
                            sig_norm, cmd_normalized
                        ),
                        display_content: format!(
                            "Failed approach for {}: {}",
                            sig_display, cmd_display
                        ),
                        relevant_paths: relevant_paths.clone(),
                        environment_scope,
                        desired_freshness: failed_desired,
                        desired_confidence: Confidence::Low,
                        allow_unconfirmed: true,
                        evidence: EvidenceCandidate {
                            session_id: session.id.clone(),
                            event_id: tu.event_id,
                            role: "tool_use".to_string(),
                            observed_at: observed_at.clone(),
                            snippet: failure_snippet.clone(),
                            outcome: outcome.as_str().to_string(),
                        },
                    });
                    extraction.timeline.push(TimelineItem::Failure(FailureObs {
                        session_id: session.id.clone(),
                        event_id: tu.event_id,
                        seq: tu.seq,
                        observed_at,
                        signature: sig_display.clone(),
                        signature_display: sig_display,
                        failed_family: command_family(raw_cmd),
                        failed_command_display: Some(cmd_display),
                        relevant_paths,
                        snippet: failure_snippet,
                    }));
                }
                CommandOutcome::OutcomeUnavailable => {
                    // Unknown outcome stays unknown and is never promoted.
                }
            }
            continue;
        }

        // Non-shell tools: component entrypoints and failure observations.
        let succeeded = !tu.is_error && tu.result_event_id.is_some();
        if succeeded && (is_read_tool(&tu.tool_name) || is_edit_tool(&tu.tool_name)) {
            if let Some(path) = tu.file_path.clone() {
                if is_entrypoint_path(&path) {
                    let display = format!("Component entrypoint: {}", path);
                    extraction.candidates.push(KnowledgeCandidate {
                        kind: KnowledgeKind::ComponentEntrypoint,
                        normalized_content: format!("entrypoint:{}", path.to_lowercase()),
                        display_content: display.clone(),
                        relevant_paths: vec![path],
                        environment_scope: EnvironmentScope::Project,
                        desired_freshness: FreshnessState::Observed,
                        desired_confidence: Confidence::Medium,
                        allow_unconfirmed: true,
                        evidence: EvidenceCandidate {
                            session_id: session.id.clone(),
                            event_id: tu.event_id,
                            role: "tool_use".to_string(),
                            observed_at: observed_at.clone(),
                            snippet: truncate_chars(&display, 240),
                            outcome: "observed".to_string(),
                        },
                    });
                }
            }
        }
        let non_shell_failure = tu.is_error
            || tu
                .result_content
                .as_deref()
                .map(shell_result_indicates_failure)
                .unwrap_or(false);
        if non_shell_failure {
            let result_text = tu.result_content.as_deref().unwrap_or(&tu.content);
            if let Some(raw_signature) = normalize_failure_signature(result_text) {
                let sig_display = redactor.redact(&raw_signature);
                let snippet =
                    truncate_chars(&redactor.redact(&collapse_whitespace(result_text)), 240);
                let relevant_paths = tu.file_path.clone().into_iter().collect();
                extraction.timeline.push(TimelineItem::Failure(FailureObs {
                    session_id: session.id.clone(),
                    event_id: tu.event_id,
                    seq: tu.seq,
                    observed_at,
                    signature: sig_display.clone(),
                    signature_display: sig_display,
                    failed_family: tool_family_from_name(&tu.tool_name),
                    failed_command_display: None,
                    relevant_paths,
                    snippet,
                }));
            }
        }
    }

    extraction
}
