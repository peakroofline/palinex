use anyhow::Result;
use chrono::Utc;
use rusqlite::{named_params, params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::date_range::DateRange;

#[derive(Debug, Clone)]
pub struct OpportunityFilter {
    pub project_id: Option<i64>,
    pub source: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpportunityEvidence {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Opportunity {
    pub id: String,
    pub section: String,
    pub section_label: String,
    pub pattern_label: String,
    pub opportunity_type: String,
    pub title: String,
    pub project_id: Option<i64>,
    pub project_name: Option<String>,
    pub projects_affected: Vec<String>,
    pub project_coverage: i64,
    pub frequency: i64,
    pub frequency_label: String,
    pub sessions_affected: i64,
    pub last_observed: Option<String>,
    pub classification: String,
    pub why_it_matters: String,
    pub suggested_intervention: String,
    pub verification_approach: String,
    pub limitations: Vec<String>,
    pub evidence: Vec<OpportunityEvidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpportunitySection {
    pub key: String,
    pub label: String,
    pub count: i64,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct OpportunitiesResponse {
    pub generated_at: String,
    pub range_from: Option<String>,
    pub range_to: Option<String>,
    pub project_id: Option<i64>,
    pub source: Option<String>,
    pub scope_projects: i64,
    pub sections: Vec<OpportunitySection>,
    pub opportunities: Vec<Opportunity>,
    pub total: i64,
    pub limitations: Vec<String>,
}

const SECTION_LABELS: &[(&str, &str)] = &[
    ("revisit", "Revisit"),
    ("automate", "Automate"),
    ("reuse_knowledge", "Reuse knowledge"),
    ("improve_agent_instructions", "Improve agent instructions"),
    ("reduce_inference", "Reduce inference"),
    ("evaluate", "Evaluate"),
];

fn section_label(key: &str) -> &'static str {
    SECTION_LABELS
        .iter()
        .find(|(k, _)| *k == key)
        .map(|(_, l)| *l)
        .unwrap_or("Opportunity")
}

fn stable_id(parts: &[&str]) -> String {
    let mut hasher = Sha256::new();
    for p in parts {
        hasher_update(&mut hasher, p.as_bytes());
        hasher_update(&mut hasher, b"|");
    }
    let digest = hasher.finalize();
    let mut out = String::new();
    for b in digest.iter().take(8) {
        use std::fmt::Write;
        let _ = write!(&mut out, "{:02x}", b);
    }
    out
}

fn hasher_update(hasher: &mut Sha256, bytes: &[u8]) {
    use sha2::Digest;
    hasher.update(bytes);
}

fn day_prefix(ts: Option<&str>) -> Option<String> {
    ts.and_then(|t| {
        let t = t.trim();
        if t.len() >= 10 {
            Some(t[..10].to_string())
        } else {
            None
        }
    })
}

fn max_day(current: &mut Option<String>, candidate: Option<String>) {
    if let Some(c) = candidate {
        if current.as_ref().map(|v| c > *v).unwrap_or(true) {
            *current = Some(c);
        }
    }
}

#[derive(Clone)]
#[allow(dead_code)] // raw session fields retained for future evidence rendering
struct SessionMeta {
    id: String,
    source: String,
    project_raw: Option<i64>,
    project_canonical: Option<i64>,
    started_at: Option<String>,
    title: Option<String>,
}

struct EventRec {
    session_id: String,
    #[allow(dead_code)] // seq retained for stable ordering/debugging parity with events table
    seq: i64,
    timestamp: Option<String>,
    role: String,
    event_type: String,
    tool_name: Option<String>,
    content: String,
    is_error: bool,
}

fn load_project_identity(conn: &Connection) -> Result<HashMap<i64, i64>> {
    let mut mut_map: HashMap<i64, i64> = HashMap::new();
    if crate::adapters::table_exists(conn, "project_identity")? {
        let mut stmt =
            conn.prepare("SELECT project_id, canonical_project_id FROM project_identity")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        for (raw, canon) in rows {
            mut_map.insert(raw, canon);
        }
    }
    Ok(mut_map)
}

fn project_name(conn: &Connection, project_id: i64) -> String {
    conn.query_row(
        "SELECT name FROM projects WHERE id = ?1",
        rusqlite::params![project_id],
        |r| r.get::<_, String>(0),
    )
    .unwrap_or_else(|_| format!("Project #{project_id}"))
}

fn project_clause(alias: &str, has_identity: bool) -> String {
    if has_identity {
        format!(
            "(:project IS NULL OR {alias}.project_id = :project OR {alias}.project_id IN (SELECT project_id FROM project_identity WHERE canonical_project_id = :project))"
        )
    } else {
        format!("(:project IS NULL OR {alias}.project_id = :project)")
    }
}

fn parse_json(content: &str) -> Option<serde_json::Value> {
    serde_json::from_str::<serde_json::Value>(content.trim()).ok()
}

fn value_string(v: &serde_json::Value, keys: &[&str]) -> Option<String> {
    if let Some(obj) = v.as_object() {
        for key in keys {
            if let Some(val) = obj.get(*key) {
                if let Some(s) = val.as_str() {
                    if !s.trim().is_empty() {
                        return Some(s.trim().to_string());
                    }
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

fn extract_path(v: &serde_json::Value) -> Option<String> {
    value_string(
        v,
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

fn extract_command(v: &serde_json::Value) -> Option<String> {
    value_string(
        v,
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

fn normalize_path(path: &str) -> String {
    let p = path.trim().replace('\\', "/");
    let p = p.trim_end_matches('/');
    p.to_lowercase()
}

fn display_path(path: &str) -> String {
    let p = path.trim().replace('\\', "/");
    let trimmed = p.trim_end_matches('/');
    if trimmed.chars().count() > 90 {
        let tail: String = trimmed
            .chars()
            .rev()
            .take(87)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        format!("…{tail}")
    } else {
        trimmed.to_string()
    }
}

fn normalize_command(cmd: &str) -> String {
    cmd.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn display_command(cmd: &str) -> String {
    let collapsed = cmd.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() > 120 {
        let short: String = collapsed.chars().take(117).collect();
        format!("{short}…")
    } else {
        collapsed
    }
}

fn is_read_tool(tool: &str) -> bool {
    let t = tool.to_lowercase();
    (t.contains("read")
        || t.contains("view_file")
        || t == "cat"
        || t.contains("open_file")
        || t.contains("get_file"))
        && !t.contains("edit")
        && !t.contains("write")
        && !t.contains("thread")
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

/// Looking around, process cleanup, temporary scripts and key exports are
/// not workflows anyone should automate.
fn is_noise_command(normalized: &str) -> bool {
    let c = normalized.replace('\\', "/");
    let first = c.split_whitespace().next().unwrap_or("");
    matches!(
        first,
        "ls" | "cd"
            | "pwd"
            | "cat"
            | "echo"
            | "export"
            | "grep"
            | "rg"
            | "sed"
            | "head"
            | "tail"
            | "which"
            | "where"
            | "find"
            | "sleep"
            | "wc"
            | "ps"
            | "tasklist"
            | "taskkill"
            | "kill"
            | "get-childitem"
            | "get-content"
            | "get-process"
            | "stop-process"
            | "select-string"
            | "test-path"
            | "set-location"
            | "start-sleep"
    ) || [
        "git status",
        "git diff",
        "git log",
        "git show",
        "git branch",
        "$env:",
    ]
    .iter()
    .any(|p| c.starts_with(p))
        || [
            "/temp/",
            "/tmp/",
            "$env:temp",
            "scratchpad",
            "api_key",
            "token=",
        ]
        .iter()
        .any(|p| c.contains(p))
}

fn times(count: i64, unit: &str) -> String {
    format!("{count} {unit}{}", if count == 1 { "" } else { "s" })
}

fn is_test_command(cmd: &str) -> bool {
    // The test tool must be what runs, not a word inside another command.
    if crate::context_retrieval::recorded_recipes(cmd).is_empty() {
        return false;
    }
    let c = cmd.to_lowercase();
    [
        "pytest",
        "cargo test",
        "cargo nextest",
        "npm test",
        "npm run test",
        "npm run lint",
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
    .any(|needle| c.contains(needle))
}

fn classify_error_signature(content: &str) -> Option<&'static str> {
    let c = content.to_lowercase();
    if c.trim().is_empty() {
        return Some("Empty error result");
    }
    if c.contains("pdftoppm") {
        return Some("Missing PDF utility (pdftoppm)");
    }
    if c.contains("command not found") || c.contains("is not recognized as") {
        return Some("Command not found");
    }
    if c.contains("string to replace not found")
        || c.contains("old_string")
        || c.contains("old string not found")
        || c.contains("could not find old")
        || c.contains("edit mismatch")
    {
        return Some("Edit target not found");
    }
    if c.contains("file has been modified")
        || c.contains("modified since")
        || c.contains("file changed since")
        || c.contains("changed since it was read")
    {
        return Some("File modified since read");
    }
    if c.contains("timed out") || c.contains("timeout") || c.contains("etimedout") {
        if c.contains("browser")
            || c.contains("screenshot")
            || c.contains("playwright")
            || c.contains("puppeteer")
        {
            return Some("Browser timeout");
        }
        return Some("Timeout");
    }
    if c.contains("permission denied")
        || c.contains("access is denied")
        || c.contains("not allowed")
        || c.contains("safety")
        || c.contains("auto mode")
        || c.contains("auto-mode")
    {
        return Some("Permission or safety denial");
    }
    if c.contains("module not found")
        || c.contains("cannot find module")
        || c.contains("no module named")
        || c.contains("missing dependency")
        || c.contains("modulenotfounderror")
    {
        return Some("Missing dependency");
    }
    if c.contains("no such file or directory")
        || c.contains("file not found")
        || c.contains("cannot find path")
        || c.contains("does not exist")
        || c.contains("enoent")
    {
        return Some("File not found");
    }
    if c.contains("api unavailable")
        || c.contains("overloaded")
        || c.contains("rate limit")
        || c.contains("connection refused")
        || c.contains("service unavailable")
        || c.contains(" 503")
    {
        return Some("Service unavailable");
    }
    if c.contains("test failed")
        || c.contains("tests failed")
        || c.contains("assertionerror")
        || c.contains("assertion failed")
        || c.contains("failed tests")
    {
        return Some("Test failure");
    }
    if c.contains("error") || c.contains("failed") {
        return Some("Other tool error");
    }
    None
}

fn control_message_kind(content: &str) -> Option<(&'static str, &'static str)> {
    let trimmed = content.trim();
    let lower = trimmed.to_lowercase();
    if lower.contains("[request interrupted by user]") {
        return Some(("interruption", "User interruption message"));
    }
    if lower.contains("continue from where you left off") {
        return Some(("continue_from_where", "Continue from where you left off"));
    }
    if lower.contains("usage limit")
        || lower.contains("hit your limit")
        || lower.contains("limit reached")
    {
        return Some(("usage_limit_resume", "Usage limit resume"));
    }
    if lower == "continue"
        || lower == "continue."
        || (lower.starts_with("continue") && lower.len() <= 40 && !lower.contains("from where"))
    {
        return Some(("continue", "Continue request"));
    }
    if lower == "try again" || lower == "try again." || lower == "retry" {
        return Some(("try_again", "Retry request"));
    }
    None
}

fn load_sessions(
    conn: &Connection,
    range: &DateRange,
    filter: &OpportunityFilter,
    identity: &HashMap<i64, i64>,
    has_identity: bool,
) -> Result<Vec<SessionMeta>> {
    let pclause = project_clause("s", has_identity);
    let sql = format!(
        "SELECT s.id, s.source_name, s.project_id, s.started_at, s.title
         FROM sessions s
         WHERE (:from IS NULL OR (s.started_at IS NOT NULL AND s.started_at != '' AND substr(s.started_at,1,10) >= :from))
           AND (:to IS NULL OR (s.started_at IS NOT NULL AND s.started_at != '' AND substr(s.started_at,1,10) <= :to))
           AND (:source IS NULL OR s.source_name = :source)
           AND {pclause}
         ORDER BY s.started_at ASC, s.id ASC"
    );
    let source = filter
        .source
        .as_deref()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            named_params! {
                ":from": range.from.as_deref(),
                ":to": range.to.as_deref(),
                ":source": source.as_deref(),
                ":project": filter.project_id,
            },
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<i64>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = Vec::new();
    for (id, source_name, project_raw, started_at, title) in rows {
        let project_canonical = project_raw.map(|p| *identity.get(&p).unwrap_or(&p));
        out.push(SessionMeta {
            id,
            source: source_name,
            project_raw,
            project_canonical,
            started_at,
            title,
        });
    }
    Ok(out)
}

fn load_events(
    conn: &Connection,
    range: &DateRange,
    filter: &OpportunityFilter,
    has_identity: bool,
) -> Result<Vec<EventRec>> {
    let pclause = project_clause("s", has_identity);
    let sql = format!(
        "SELECT e.session_id, e.seq, e.timestamp, e.role, e.event_type, e.tool_name,
                COALESCE(substr(e.content,1,4000),''), e.is_error
         FROM events e JOIN sessions s ON s.id = e.session_id
         WHERE (
                 e.event_type = 'tool_use'
                 OR (e.event_type = 'tool_result' AND e.is_error = 1)
                 OR (e.role = 'user' AND (
                       lower(COALESCE(e.content,'')) LIKE '%[request interrupted by user]%'
                       OR lower(COALESCE(e.content,'')) LIKE '%continue from where you left off%'
                       OR lower(COALESCE(e.content,'')) LIKE '%usage limit%'
                       OR lower(COALESCE(e.content,'')) LIKE '%hit your limit%'
                       OR lower(COALESCE(e.content,'')) LIKE '%limit reached%'
                       OR lower(trim(COALESCE(e.content,''))) IN ('continue','continue.','try again','try again.','retry')
                       OR (lower(trim(COALESCE(e.content,''))) LIKE 'continue %' AND length(trim(COALESCE(e.content,''))) <= 40)
                 ))
               )
           AND (:from IS NULL OR substr(COALESCE(e.timestamp, s.started_at),1,10) >= :from)
           AND (:to IS NULL OR substr(COALESCE(e.timestamp, s.started_at),1,10) <= :to)
           AND (:source IS NULL OR s.source_name = :source)
           AND {pclause}
         ORDER BY e.session_id ASC, e.seq ASC"
    );
    let source = filter
        .source
        .as_deref()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            named_params! {
                ":from": range.from.as_deref(),
                ":to": range.to.as_deref(),
                ":source": source.as_deref(),
                ":project": filter.project_id,
            },
            |r| {
                Ok(EventRec {
                    session_id: r.get(0)?,
                    seq: r.get(1)?,
                    timestamp: r.get(2)?,
                    role: r.get(3)?,
                    event_type: r.get(4)?,
                    tool_name: r.get(5)?,
                    content: r.get(6)?,
                    is_error: r.get::<_, i64>(7)? != 0,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[derive(Default)]
struct ReadGroup {
    display: String,
    reads: i64,
    sessions: HashMap<String, i64>,
    last_observed: Option<String>,
    #[allow(dead_code)] // retained for future per-project drill-down
    project_id: i64,
}

#[derive(Default)]
struct NoEditGroup {
    display: String,
    repeats: i64,
    sessions: HashMap<String, i64>,
    last_observed: Option<String>,
    #[allow(dead_code)] // retained for future per-project drill-down
    project_id: i64,
}

#[derive(Default)]
struct CommandGroup {
    display: String,
    runs: i64,
    sessions: HashMap<String, i64>,
    last_observed: Option<String>,
    #[allow(dead_code)] // retained for future per-project drill-down
    project_id: i64,
}

#[derive(Default)]
struct ErrorGroup {
    count: i64,
    sessions: HashMap<String, i64>,
    projects: HashMap<i64, i64>,
    last_observed: Option<String>,
    last_source: Option<String>,
}

#[derive(Default)]
struct ControlGroup {
    count: i64,
    sessions: HashMap<String, i64>,
    projects: HashMap<i64, i64>,
    last_observed: Option<String>,
}

#[derive(Default)]
struct SequenceGroup {
    display: String,
    occurrences: i64,
    sessions: HashMap<String, i64>,
    last_observed: Option<String>,
    project_id: i64,
}

fn project_display(conn: &Connection, project_id: Option<i64>) -> (Option<i64>, String) {
    match project_id {
        Some(pid) if pid > 0 => (Some(pid), project_name(conn, pid)),
        _ => (None, "Unlinked sessions".to_string()),
    }
}

fn make_evidence(
    sessions: &HashMap<String, i64>,
    meta: &HashMap<String, SessionMeta>,
    note_prefix: &str,
) -> Vec<OpportunityEvidence> {
    let mut entries: Vec<(&String, &i64)> = sessions.iter().collect();
    entries.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    entries
        .into_iter()
        .take(5)
        .map(|(sid, count)| {
            let m = meta.get(sid);
            OpportunityEvidence {
                session_id: Some(sid.clone()),
                project_id: m.and_then(|x| x.project_canonical),
                source: m.map(|x| x.source.clone()),
                date: m.and_then(|x| day_prefix(x.started_at.as_deref())),
                note: Some(format!("{} in this session: {}", note_prefix, count)),
            }
        })
        .collect()
}

pub fn get_opportunities(
    conn: &Connection,
    range: &DateRange,
    filter: &OpportunityFilter,
) -> Result<OpportunitiesResponse> {
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS opportunity_cache_entries (
            cache_key TEXT PRIMARY KEY,
            logical_scope TEXT NOT NULL,
            analysis_version TEXT NOT NULL,
            fingerprint TEXT NOT NULL,
            response_json TEXT NOT NULL,
            generated_at TEXT NOT NULL
        );
        CREATE INDEX IF NOT EXISTS idx_opportunity_cache_scope ON opportunity_cache_entries(logical_scope);",
    )?;
    let source = filter
        .source
        .as_deref()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "all".to_string());
    let logical_scope = format!(
        "opportunities_v1|from={}|to={}|project={}|source={}",
        range.from.as_deref().unwrap_or("all"),
        range.to.as_deref().unwrap_or("all"),
        filter
            .project_id
            .map(|v| v.to_string())
            .unwrap_or_else(|| "all".to_string()),
        source
    );
    let fingerprint = crate::insights::data_fingerprint(conn)?;
    let cache_key = format!("{}|fp={}", logical_scope, fingerprint);
    let cached: Option<String> = conn
        .query_row(
            "SELECT response_json FROM opportunity_cache_entries WHERE cache_key = ?1",
            params![cache_key],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(json) = cached {
        if let Ok(resp) = serde_json::from_str::<OpportunitiesResponse>(&json) {
            return Ok(resp);
        }
    }
    let resp = compute_opportunities(conn, range, filter)?;
    let json = serde_json::to_string(&resp)?;
    conn.execute(
        "DELETE FROM opportunity_cache_entries WHERE logical_scope = ?1",
        params![logical_scope],
    )?;
    conn.execute(
        "INSERT OR REPLACE INTO opportunity_cache_entries
         (cache_key, logical_scope, analysis_version, fingerprint, response_json, generated_at)
         VALUES (?1, ?2, '1', ?3, ?4, ?5)",
        params![
            cache_key,
            logical_scope,
            fingerprint,
            json,
            resp.generated_at
        ],
    )?;
    Ok(resp)
}

fn compute_opportunities(
    conn: &Connection,
    range: &DateRange,
    filter: &OpportunityFilter,
) -> Result<OpportunitiesResponse> {
    let identity = load_project_identity(conn)?;
    let has_identity = crate::adapters::table_exists(conn, "project_identity")?;
    let sessions = load_sessions(conn, range, filter, &identity, has_identity)?;
    let session_meta: HashMap<String, SessionMeta> =
        sessions.iter().map(|s| (s.id.clone(), s.clone())).collect();
    let events = load_events(conn, range, filter, has_identity)?;
    let scope_projects: BTreeSet<i64> = sessions
        .iter()
        .filter_map(|s| s.project_canonical)
        .collect();

    let mut opportunities: Vec<Opportunity> = Vec::new();
    let limitations: Vec<String> = vec![
        "Detectors use deterministic rules over recorded tool events; repeated activity is not classified as waste automatically.".to_string(),
        "Cross-session patterns exclude sessions without a project link where canonical project scoping is required.".to_string(),
    ];

    let mut read_groups: BTreeMap<(i64, String), ReadGroup> = BTreeMap::new();
    let mut no_edit_groups: BTreeMap<(i64, String), NoEditGroup> = BTreeMap::new();
    let mut command_groups: BTreeMap<(i64, String), CommandGroup> = BTreeMap::new();
    let mut test_groups: BTreeMap<(i64, String), CommandGroup> = BTreeMap::new();
    let mut error_groups: BTreeMap<String, ErrorGroup> = BTreeMap::new();
    let mut control_groups: BTreeMap<String, ControlGroup> = BTreeMap::new();
    let mut sequence_groups: BTreeMap<(i64, String), SequenceGroup> = BTreeMap::new();
    let mut project_test_stats: BTreeMap<i64, (i64, HashSet<String>, Option<String>)> =
        BTreeMap::new();

    let mut current_session: Option<String> = None;
    let mut reads_since_edit: HashMap<String, i64> = HashMap::new();
    let mut session_commands: Vec<String> = Vec::new();
    let mut session_command_display: HashMap<String, String> = HashMap::new();

    let flush_sequences =
        |session_id: &str,
         project_id: i64,
         commands: &[String],
         displays: &HashMap<String, String>,
         date: Option<&str>,
         sequence_groups: &mut BTreeMap<(i64, String), SequenceGroup>| {
            if commands.len() < 2 {
                return;
            }
            let mut seen: HashMap<String, (i64, String)> = HashMap::new();
            for len in [2usize, 3usize] {
                if commands.len() < len {
                    continue;
                }
                for window in commands.windows(len) {
                    if window.iter().all(|c| c == &window[0]) {
                        continue;
                    }
                    let key = window.join(" -> ");
                    let display = window
                        .iter()
                        .map(|c| displays.get(c).cloned().unwrap_or_else(|| c.clone()))
                        .collect::<Vec<_>>()
                        .join(" → ");
                    let entry = seen.entry(key).or_insert((0, display));
                    entry.0 += 1;
                }
            }
            for (key, (count, display)) in seen {
                let g = sequence_groups
                    .entry((project_id, key))
                    .or_insert_with(|| SequenceGroup {
                        display,
                        ..Default::default()
                    });
                g.occurrences += count;
                *g.sessions.entry(session_id.to_string()).or_insert(0) += count;
                g.project_id = project_id;
                max_day(&mut g.last_observed, date.map(|d| d.to_string()));
            }
        };

    for ev in &events {
        let meta = session_meta.get(&ev.session_id);
        let project_id = meta.and_then(|m| m.project_canonical).unwrap_or(0);
        let date = day_prefix(ev.timestamp.as_deref())
            .or_else(|| meta.and_then(|m| day_prefix(m.started_at.as_deref())));

        if current_session.as_deref() != Some(ev.session_id.as_str()) {
            if let Some(prev) = current_session.take() {
                let prev_project = session_meta
                    .get(&prev)
                    .and_then(|m| m.project_canonical)
                    .unwrap_or(0);
                let prev_date = session_meta
                    .get(&prev)
                    .and_then(|m| day_prefix(m.started_at.as_deref()));
                flush_sequences(
                    &prev,
                    prev_project,
                    &session_commands,
                    &session_command_display,
                    prev_date.as_deref(),
                    &mut sequence_groups,
                );
            }
            current_session = Some(ev.session_id.clone());
            reads_since_edit.clear();
            session_commands.clear();
            session_command_display.clear();
        }

        if ev.event_type == "tool_use" {
            let tool = ev.tool_name.as_deref().unwrap_or("");
            let read_tool = is_read_tool(tool);
            let edit_tool = !read_tool && is_edit_tool(tool);
            let shell_tool = !read_tool && !edit_tool && is_shell_tool(tool);
            if !read_tool && !edit_tool && !shell_tool {
                continue;
            }
            let args = parse_json(&ev.content);
            if read_tool {
                if let Some(path) = args.as_ref().and_then(extract_path) {
                    let key = normalize_path(&path);
                    if key.is_empty() {
                        continue;
                    }
                    if project_id > 0 {
                        let g = read_groups
                            .entry((project_id, key.clone()))
                            .or_insert_with(|| ReadGroup {
                                display: display_path(&path),
                                project_id,
                                ..Default::default()
                            });
                        g.reads += 1;
                        *g.sessions.entry(ev.session_id.clone()).or_insert(0) += 1;
                        max_day(&mut g.last_observed, date.clone());
                    }
                    let prior = *reads_since_edit.get(&key).unwrap_or(&0);
                    if prior > 0 {
                        let ne = no_edit_groups
                            .entry((project_id, key.clone()))
                            .or_insert_with(|| NoEditGroup {
                                display: display_path(&path),
                                project_id,
                                ..Default::default()
                            });
                        ne.repeats += 1;
                        *ne.sessions.entry(ev.session_id.clone()).or_insert(0) += 1;
                        max_day(&mut ne.last_observed, date.clone());
                    }
                    reads_since_edit.insert(key, prior + 1);
                }
            } else if edit_tool {
                if let Some(path) = args.as_ref().and_then(extract_path) {
                    let key = normalize_path(&path);
                    reads_since_edit.remove(&key);
                } else {
                    reads_since_edit.clear();
                }
            } else if shell_tool {
                if let Some(cmd) = args.as_ref().and_then(extract_command) {
                    let key = normalize_command(&cmd);
                    if key.is_empty() {
                        continue;
                    }
                    let display = display_command(&cmd);
                    session_commands.push(key.clone());
                    session_command_display
                        .entry(key.clone())
                        .or_insert_with(|| display.clone());
                    if project_id > 0 || meta.is_some() {
                        if is_test_command(&cmd) {
                            let g =
                                test_groups
                                    .entry((project_id, key.clone()))
                                    .or_insert_with(|| CommandGroup {
                                        display: display.clone(),
                                        project_id,
                                        ..Default::default()
                                    });
                            g.runs += 1;
                            *g.sessions.entry(ev.session_id.clone()).or_insert(0) += 1;
                            max_day(&mut g.last_observed, date.clone());
                            if project_id > 0 {
                                let entry = project_test_stats
                                    .entry(project_id)
                                    .or_insert_with(|| (0, HashSet::new(), None));
                                entry.0 += 1;
                                entry.1.insert(ev.session_id.clone());
                                max_day(&mut entry.2, date.clone());
                            }
                        } else {
                            let g = command_groups
                                .entry((project_id, key.clone()))
                                .or_insert_with(|| CommandGroup {
                                    display: display.clone(),
                                    project_id,
                                    ..Default::default()
                                });
                            g.runs += 1;
                            *g.sessions.entry(ev.session_id.clone()).or_insert(0) += 1;
                            max_day(&mut g.last_observed, date.clone());
                        }
                    }
                }
            }
        } else if ev.event_type == "tool_result" && ev.is_error {
            if let Some(sig) = classify_error_signature(&ev.content) {
                let g = error_groups.entry(sig.to_string()).or_default();
                g.count += 1;
                *g.sessions.entry(ev.session_id.clone()).or_insert(0) += 1;
                if project_id > 0 {
                    *g.projects.entry(project_id).or_insert(0) += 1;
                }
                max_day(&mut g.last_observed, date.clone());
                g.last_source = meta.map(|m| m.source.clone());
            }
        } else if ev.role == "user" {
            if let Some((kind, label)) = control_message_kind(&ev.content) {
                let g = control_groups.entry(kind.to_string()).or_default();
                g.count += 1;
                *g.sessions.entry(ev.session_id.clone()).or_insert(0) += 1;
                if project_id > 0 {
                    *g.projects.entry(project_id).or_insert(0) += 1;
                }
                max_day(&mut g.last_observed, date.clone());
                let _ = label;
            }
        }
    }
    if let Some(prev) = current_session.take() {
        let prev_project = session_meta
            .get(&prev)
            .and_then(|m| m.project_canonical)
            .unwrap_or(0);
        let prev_date = session_meta
            .get(&prev)
            .and_then(|m| day_prefix(m.started_at.as_deref()));
        flush_sequences(
            &prev,
            prev_project,
            &session_commands,
            &session_command_display,
            prev_date.as_deref(),
            &mut sequence_groups,
        );
    }

    // 1. Repeated file reads across sessions.
    {
        let mut items: Vec<((i64, String), ReadGroup)> = read_groups
            .into_iter()
            .filter(|(_, g)| g.reads >= 3 && g.sessions.len() >= 2)
            .collect();
        items.sort_by(|a, b| {
            b.1.sessions
                .len()
                .cmp(&a.1.sessions.len())
                .then_with(|| b.1.reads.cmp(&a.1.reads))
        });
        for ((project_id, key), g) in items.into_iter().take(8) {
            let (pid, pname) = project_display(conn, Some(project_id));
            let projects = vec![pname.clone()];
            let sessions_n = g.sessions.len() as i64;
            let title = format!(
                "{} was read {} times across {} sessions in {}",
                g.display, g.reads, sessions_n, pname
            );
            opportunities.push(Opportunity {
                id: stable_id(&["repeated_reads", &project_id.to_string(), &key]),
                section: "reuse_knowledge".to_string(),
                section_label: section_label("reuse_knowledge").to_string(),
                pattern_label: "Repeated context retrieval".to_string(),
                opportunity_type: "repeated_file_reads_across_sessions".to_string(),
                title,
                project_id: pid,
                project_name: Some(pname),
                projects_affected: projects,
                project_coverage: 1,
                frequency: g.reads,
                frequency_label: "read events".to_string(),
                sessions_affected: sessions_n,
                last_observed: g.last_observed.clone(),
                classification: "observed".to_string(),
                why_it_matters: "The same file is retrieved across multiple sessions in this project. A concise project map or cached file summary can reduce repeated context rebuilding.".to_string(),
                suggested_intervention: "Generate a short repo map or cached summary for this file and reference it from project instructions or a skill.".to_string(),
                verification_approach: "Compare read events for this file per session before and after adding the summary; check that task outcomes do not worsen.".to_string(),
                limitations: vec![
                    "Repeated reads may target different line ranges or verify edits; this is not automatically waste.".to_string(),
                ],
                evidence: make_evidence(&g.sessions, &session_meta, "reads"),
            });
        }
    }

    // 2. Repeated reads without observed edits.
    {
        let mut items: Vec<((i64, String), NoEditGroup)> = no_edit_groups
            .into_iter()
            .filter(|(_, g)| g.repeats >= 2)
            .collect();
        items.sort_by(|a, b| {
            b.1.repeats
                .cmp(&a.1.repeats)
                .then_with(|| b.1.sessions.len().cmp(&a.1.sessions.len()))
        });
        for ((project_id, key), g) in items.into_iter().take(8) {
            let (pid, pname) = project_display(
                conn,
                if project_id > 0 {
                    Some(project_id)
                } else {
                    None
                },
            );
            let sessions_n = g.sessions.len() as i64;
            opportunities.push(Opportunity {
                id: stable_id(&["no_edit_reads", &project_id.to_string(), &key]),
                section: "reduce_inference".to_string(),
                section_label: section_label("reduce_inference").to_string(),
                pattern_label: "Repeated context retrieval".to_string(),
                opportunity_type: "repeated_reads_without_edits".to_string(),
                title: format!(
                    "{} was re-read without an observed edit {} times across {} sessions",
                    g.display, g.repeats, sessions_n
                ),
                project_id: pid,
                project_name: Some(pname.clone()),
                projects_affected: vec![pname],
                project_coverage: 1,
                frequency: g.repeats,
                frequency_label: "no-edit re-reads".to_string(),
                sessions_affected: sessions_n,
                last_observed: g.last_observed.clone(),
                classification: "inferred".to_string(),
                why_it_matters: "Re-reading a file without an intervening recorded edit can repeat context retrieval. It may also be intentional verification, so inspect the supporting sessions first.".to_string(),
                suggested_intervention: "Add an edit-state check or cached summary before re-reading; confirm the workflow does not rely on the repeated read.".to_string(),
                verification_approach: "Count no-edit re-reads per session before and after the change and compare unresolved errors and tokens per session.".to_string(),
                limitations: vec![
                    "Edit detection depends on tool names and structured arguments; edits made through other tools may not reset the read state.".to_string(),
                    "Repeated reads are not classified as waste automatically.".to_string(),
                ],
                evidence: make_evidence(&g.sessions, &session_meta, "no-edit re-reads"),
            });
        }
    }

    // 3. Frequently repeated commands and recurring test commands.
    {
        let mut items: Vec<((i64, String), CommandGroup)> = command_groups
            .into_iter()
            .filter(|((_, key), g)| g.runs >= 5 && g.sessions.len() >= 2 && !is_noise_command(key))
            .collect();
        items.sort_by_key(|(_, g)| std::cmp::Reverse(g.runs));
        for ((project_id, key), g) in items.into_iter().take(8) {
            let (pid, pname) = project_display(
                conn,
                if project_id > 0 {
                    Some(project_id)
                } else {
                    None
                },
            );
            let sessions_n = g.sessions.len() as i64;
            opportunities.push(Opportunity {
                id: stable_id(&["repeated_command", &project_id.to_string(), &key]),
                section: "automate".to_string(),
                section_label: section_label("automate").to_string(),
                pattern_label: "Potential reusable workflow".to_string(),
                opportunity_type: "frequently_repeated_commands".to_string(),
                title: format!(
                    "`{}` ran {} across {}",
                    g.display,
                    times(g.runs, "time"),
                    times(sessions_n, "session")
                ),
                project_id: pid,
                project_name: Some(pname.clone()),
                projects_affected: vec![pname],
                project_coverage: 1,
                frequency: g.runs,
                frequency_label: "runs".to_string(),
                sessions_affected: sessions_n,
                last_observed: g.last_observed.clone(),
                classification: "observed".to_string(),
                why_it_matters: "A command is invoked frequently in this project. Encoding it as a project script or documented recipe can reduce repetition and argument drift.".to_string(),
                suggested_intervention: "Add a project script or documented command recipe and reference it from project instructions.".to_string(),
                verification_approach: "Compare manual invocations, errors and time per task before and after adding the script.".to_string(),
                limitations: vec![
                    "Command extraction depends on shell tool arguments; pipelines and aliases may normalize differently.".to_string(),
                    "Repeated commands may be intentional experiment sweeps.".to_string(),
                ],
                evidence: make_evidence(&g.sessions, &session_meta, "runs"),
            });
        }

        let mut tests: Vec<((i64, String), CommandGroup)> = test_groups
            .into_iter()
            .filter(|(_, g)| g.runs >= 3 && (g.sessions.len() >= 2 || g.runs >= 5))
            .collect();
        tests.sort_by_key(|(_, g)| std::cmp::Reverse(g.runs));
        for ((project_id, key), g) in tests.into_iter().take(8) {
            let (pid, pname) = project_display(
                conn,
                if project_id > 0 {
                    Some(project_id)
                } else {
                    None
                },
            );
            let sessions_n = g.sessions.len() as i64;
            opportunities.push(Opportunity {
                id: stable_id(&["recurring_test", &project_id.to_string(), &key]),
                section: "automate".to_string(),
                section_label: section_label("automate").to_string(),
                pattern_label: "Potential reusable workflow".to_string(),
                opportunity_type: "recurring_test_commands".to_string(),
                title: format!(
                    "`{}` ran {} across {}",
                    g.display,
                    times(g.runs, "time"),
                    times(sessions_n, "session")
                ),
                project_id: pid,
                project_name: Some(pname.clone()),
                projects_affected: vec![pname],
                project_coverage: 1,
                frequency: g.runs,
                frequency_label: "test runs".to_string(),
                sessions_affected: sessions_n,
                last_observed: g.last_observed.clone(),
                classification: "observed".to_string(),
                why_it_matters: "The same test command is run repeatedly. Documenting it as a project test recipe and pairing it with a deterministic hook can make verification predictable.".to_string(),
                suggested_intervention: "Capture this as a documented test recipe or post-edit verification hook; reuse recorded results instead of rerunning unchanged tests.".to_string(),
                verification_approach: "Track test runs per session, failures and time-to-resolution before and after adding the hook or recipe.".to_string(),
                limitations: vec![
                    "Test command detection uses keyword rules and may miss custom wrappers.".to_string(),
                ],
                evidence: make_evidence(&g.sessions, &session_meta, "test runs"),
            });
        }
    }

    // 4. Recurring script sequences.
    {
        let mut items: Vec<((i64, String), SequenceGroup)> = sequence_groups
            .into_iter()
            .filter(|((_, key), g)| {
                g.occurrences >= 3
                    && g.sessions.len() >= 2
                    && !key.split(" -> ").any(is_noise_command)
            })
            .collect();
        // Overlapping windows over the same sessions are one workflow. Keep the
        // longest, most frequent one.
        items.sort_by_key(|((_, key), g)| {
            std::cmp::Reverse((g.occurrences, key.matches(" -> ").count()))
        });
        let mut shown: HashSet<(i64, Vec<String>)> = HashSet::new();
        items.retain(|((project_id, _), g)| {
            let mut ids: Vec<String> = g.sessions.keys().cloned().collect();
            ids.sort();
            shown.insert((*project_id, ids))
        });
        for ((project_id, key), g) in items.into_iter().take(6) {
            let (pid, pname) = project_display(
                conn,
                if project_id > 0 {
                    Some(project_id)
                } else {
                    None
                },
            );
            let sessions_n = g.sessions.len() as i64;
            opportunities.push(Opportunity {
                id: stable_id(&["script_sequence", &project_id.to_string(), &key]),
                section: "automate".to_string(),
                section_label: section_label("automate").to_string(),
                pattern_label: "Potential reusable workflow".to_string(),
                opportunity_type: "recurring_script_sequences".to_string(),
                title: format!(
                    "{} ran in this order {} across {}",
                    g.display,
                    times(g.occurrences, "time"),
                    times(sessions_n, "session")
                ),
                project_id: pid,
                project_name: Some(pname.clone()),
                projects_affected: vec![pname],
                project_coverage: 1,
                frequency: g.occurrences,
                frequency_label: "occurrences".to_string(),
                sessions_affected: sessions_n,
                last_observed: g.last_observed.clone(),
                classification: "inferred".to_string(),
                why_it_matters: "The same short sequence of shell commands recurs in this project. It is a candidate for a reusable script or hook, though it may be an intentional sweep.".to_string(),
                suggested_intervention: format!("Consider encoding the sequence as a script or project hook: {}", g.display),
                verification_approach: "Compare sequence occurrences, failures and time per task before and after introducing the script.".to_string(),
                limitations: vec![
                    "Sequence detection uses adjacent recorded shell commands and may include unrelated commands.".to_string(),
                ],
                evidence: make_evidence(&g.sessions, &session_meta, "occurrences"),
            });
        }
    }

    // 5. Repeated environment errors.
    {
        let mut items: Vec<(String, ErrorGroup)> = error_groups
            .into_iter()
            .filter(|(_, g)| g.count >= 3 && g.sessions.len() >= 2)
            .collect();
        items.sort_by_key(|(_, g)| std::cmp::Reverse(g.count));
        for (sig, g) in items.into_iter().take(8) {
            let projects: Vec<String> = g
                .projects
                .keys()
                .map(|pid| project_name(conn, *pid))
                .collect();
            let single_pid = if g.projects.len() == 1 {
                g.projects.keys().next().copied()
            } else {
                None
            };
            let sessions_n = g.sessions.len() as i64;
            opportunities.push(Opportunity {
                id: stable_id(&["env_error", &sig]),
                section: "improve_agent_instructions".to_string(),
                section_label: section_label("improve_agent_instructions").to_string(),
                pattern_label: "Recurring environment issue".to_string(),
                opportunity_type: "repeated_environment_errors".to_string(),
                title: format!(
                    "{} recurred {} times across {} sessions",
                    sig, g.count, sessions_n
                ),
                project_id: single_pid,
                project_name: single_pid.map(|pid| project_name(conn, pid)),
                project_coverage: projects.len() as i64,
                projects_affected: projects,
                frequency: g.count,
                frequency_label: "error events".to_string(),
                sessions_affected: sessions_n,
                last_observed: g.last_observed.clone(),
                classification: "observed".to_string(),
                why_it_matters: "This error signature recurs across sessions. A setup check, troubleshooting note or agent instruction can prevent repeat discovery.".to_string(),
                suggested_intervention: "Add a preflight check or concise troubleshooting instruction for this error in the affected project instructions.".to_string(),
                verification_approach: "Track this error signature per session before and after the instruction or preflight check is added.".to_string(),
                limitations: vec![
                    "Error signatures use deterministic keyword matching over recorded tool results; recurrence is not proof of avoidability.".to_string(),
                    "Sources with incomplete error detection may undercount occurrences.".to_string(),
                ],
                evidence: make_evidence(&g.sessions, &session_meta, "occurrences"),
            });
        }
    }

    // 6. Repeated interruption and resumption patterns.
    {
        let mut items: Vec<(String, ControlGroup)> = control_groups
            .into_iter()
            .filter(|(_, g)| g.count >= 2 && (g.sessions.len() >= 2 || g.count >= 4))
            .collect();
        items.sort_by_key(|(_, g)| std::cmp::Reverse(g.count));
        for (kind, g) in items.into_iter().take(6) {
            let label = match kind.as_str() {
                "interruption" => "User interruption message",
                "continue" => "Continue request",
                "continue_from_where" => "Continue from where you left off",
                "usage_limit_resume" => "Usage limit resume",
                "try_again" => "Retry request",
                _ => "Control message",
            };
            let projects: Vec<String> = g
                .projects
                .keys()
                .map(|pid| project_name(conn, *pid))
                .collect();
            let single_pid = if g.projects.len() == 1 {
                g.projects.keys().next().copied()
            } else {
                None
            };
            let sessions_n = g.sessions.len() as i64;
            opportunities.push(Opportunity {
                id: stable_id(&["interruption", &kind]),
                section: "revisit".to_string(),
                section_label: section_label("revisit").to_string(),
                pattern_label: "Repeated interruption and resumption".to_string(),
                opportunity_type: "repeated_interruption_resumption".to_string(),
                title: format!(
                    "{} occurred {} times across {} sessions",
                    label, g.count, sessions_n
                ),
                project_id: single_pid,
                project_name: single_pid.map(|pid| project_name(conn, pid)),
                project_coverage: projects.len() as i64,
                projects_affected: projects,
                frequency: g.count,
                frequency_label: "messages".to_string(),
                sessions_affected: sessions_n,
                last_observed: g.last_observed.clone(),
                classification: "observed".to_string(),
                why_it_matters: "Interruptions and resumption messages add context re-establishment overhead. They may indicate long-running tasks, limits, or workflow friction.".to_string(),
                suggested_intervention: "Add session resume briefs or checkpoints and split long tasks into smaller verified steps.".to_string(),
                verification_approach: "Track interruption/resume messages per session and time between resume and the next edit before and after the change.".to_string(),
                limitations: vec![
                    "Control-message detection uses deterministic text rules and may include UI or automation artifacts in some sources.".to_string(),
                ],
                evidence: make_evidence(&g.sessions, &session_meta, "occurrences"),
            });
        }
    }

    // 7. Evaluation environment candidates from repeated test workflows.
    {
        let mut items: Vec<(i64, i64, HashSet<String>, Option<String>)> = project_test_stats
            .into_iter()
            .filter(|(_, (runs, sessions, _))| *runs >= 5 && sessions.len() >= 2)
            .map(|(pid, (runs, sessions, last))| (pid, runs, sessions, last))
            .collect();
        items.sort_by_key(|(_, runs, _, _)| std::cmp::Reverse(*runs));
        for (pid, runs, sessions, last) in items.into_iter().take(5) {
            let pname = project_name(conn, pid);
            let sessions_n = sessions.len() as i64;
            let session_counts: HashMap<String, i64> =
                sessions.iter().map(|sid| (sid.clone(), 1)).collect();
            opportunities.push(Opportunity {
                id: stable_id(&["evaluate", &pid.to_string()]),
                section: "evaluate".to_string(),
                section_label: section_label("evaluate").to_string(),
                pattern_label: "Evaluation candidate".to_string(),
                opportunity_type: "evaluation_environment_candidate".to_string(),
                title: format!(
                    "{} has {} test runs across {} sessions",
                    pname, runs, sessions_n
                ),
                project_id: Some(pid),
                project_name: Some(pname.clone()),
                projects_affected: vec![pname],
                project_coverage: 1,
                frequency: runs,
                frequency_label: "test runs".to_string(),
                sessions_affected: sessions_n,
                last_observed: last,
                classification: "inferred".to_string(),
                why_it_matters: "Repeated test workflows in this project make it a candidate for a reproducible evaluation environment.".to_string(),
                suggested_intervention: "Capture the base commit, test command and acceptance criteria as an isolated evaluation fixture.".to_string(),
                verification_approach: "Run reference-pass and start-fail checks in an isolated environment; do not mark verified until independently executed.".to_string(),
                limitations: vec![
                    "Test run counts come from recorded shell commands and do not prove reproducibility.".to_string(),
                ],
                evidence: make_evidence(&session_counts, &session_meta, "test runs recorded"),
            });
        }
    }

    // Deterministic ordering: section order, then frequency descending.
    let section_order = |s: &str| -> usize {
        SECTION_LABELS
            .iter()
            .position(|(k, _)| *k == s)
            .unwrap_or(99)
    };
    opportunities.sort_by(|a, b| {
        section_order(&a.section)
            .cmp(&section_order(&b.section))
            .then_with(|| b.frequency.cmp(&a.frequency))
            .then_with(|| a.title.cmp(&b.title))
    });

    let mut counts: BTreeMap<&str, i64> = BTreeMap::new();
    for o in &opportunities {
        *counts.entry(o.section.as_str()).or_insert(0) += 1;
    }
    let sections: Vec<OpportunitySection> = SECTION_LABELS
        .iter()
        .filter_map(|(key, label)| {
            counts.get(key).map(|count| OpportunitySection {
                key: key.to_string(),
                label: label.to_string(),
                count: *count,
            })
        })
        .collect();

    let total = opportunities.len() as i64;
    Ok(OpportunitiesResponse {
        generated_at: Utc::now().to_rfc3339(),
        range_from: range.from.clone(),
        range_to: range.to.clone(),
        project_id: filter.project_id,
        source: filter.source.clone(),
        scope_projects: scope_projects.len() as i64,
        sections,
        opportunities,
        total,
        limitations,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::memory_db;

    fn seed_activity(conn: &Connection) {
        conn.execute_batch(
            "INSERT INTO projects (id,name,root_path,created_at,updated_at) VALUES
                (1,'repo-a','/tmp/synthetic/a','2026-01-01','2026-01-01'),
                (2,'repo-b','/tmp/synthetic/b','2026-01-01','2026-01-01');
             INSERT INTO sessions (id,source_name,project_id,title,primary_model,started_at) VALUES
                ('s1','claude_code',1,'One','claude-opus-5-5','2026-06-01T10:00:00Z'),
                ('s2','claude_code',1,'Two','claude-opus-5-5','2026-06-02T10:00:00Z'),
                ('s3','claude_code',2,'Three','claude-opus-5-5','2026-06-03T10:00:00Z');",
        )
        .unwrap();
        let mut seq = 0i64;
        for (sid, ts) in [
            ("s1", "2026-06-01T10:00:00Z"),
            ("s2", "2026-06-02T10:00:00Z"),
        ] {
            for (tool, content) in [
                ("Read", r#"{"file_path":"/tmp/synthetic/a/src/main.rs"}"#),
                ("Read", r#"{"file_path":"/tmp/synthetic/a/src/main.rs"}"#),
                ("Bash", r#"{"command":"cargo test"}"#),
                ("Bash", r#"{"command":"cargo test"}"#),
                ("Bash", r#"{"command":"cargo test"}"#),
                ("Bash", r#"{"command":"cargo test"}"#),
                ("Bash", r#"{"command":"cargo fmt"}"#),
                ("Bash", r#"{"command":"cargo fmt"}"#),
                ("Bash", r#"{"command":"cargo fmt"}"#),
                ("Bash", r#"{"command":"cargo fmt"}"#),
                ("Bash", r#"{"command":"cargo fmt"}"#),
            ] {
                seq += 1;
                conn.execute(
                    "INSERT INTO events (session_id,seq,timestamp,role,event_type,tool_name,content) VALUES (?1,?2,?3,'assistant','tool_use',?4,?5)",
                    rusqlite::params![sid, seq, ts, tool, content],
                )
                .unwrap();
            }
            seq += 1;
            conn.execute(
                "INSERT INTO events (session_id,seq,timestamp,role,event_type,is_error,content) VALUES (?1,?2,?3,'tool','tool_result',1,'command not found: pdftoppm')",
                rusqlite::params![sid, seq, ts],
            )
            .unwrap();
            seq += 1;
            conn.execute(
                "INSERT INTO events (session_id,seq,timestamp,role,event_type,content) VALUES (?1,?2,?3,'user','message','[request interrupted by user]')",
                rusqlite::params![sid, seq, ts],
            )
            .unwrap();
        }
        // third session also has env error and interruption for cross-session threshold
        seq += 1;
        conn.execute(
            "INSERT INTO events (session_id,seq,timestamp,role,event_type,is_error,content) VALUES ('s3',?1,'2026-06-03T10:00:00Z','tool','tool_result',1,'command not found: pdftoppm')",
            rusqlite::params![seq],
        )
        .unwrap();
        seq += 1;
        conn.execute(
            "INSERT INTO events (session_id,seq,timestamp,role,event_type,content) VALUES ('s3',?1,'2026-06-03T10:00:00Z','user','message','[request interrupted by user]')",
            rusqlite::params![seq],
        )
        .unwrap();
    }

    #[test]
    fn generates_deterministic_opportunities_from_synthetic_activity() {
        let conn = memory_db();
        seed_activity(&conn);
        let range = DateRange::from_strs(Some("2026-06-01"), Some("2026-06-30"));
        let filter = OpportunityFilter {
            project_id: None,
            source: None,
        };
        let resp = get_opportunities(&conn, &range, &filter).unwrap();
        assert!(!resp.opportunities.is_empty());
        assert!(resp
            .opportunities
            .iter()
            .any(|o| o.opportunity_type == "repeated_file_reads_across_sessions"));
        assert!(resp
            .opportunities
            .iter()
            .any(|o| o.opportunity_type == "repeated_reads_without_edits"));
        assert!(resp
            .opportunities
            .iter()
            .any(|o| o.opportunity_type == "recurring_test_commands"));
        assert!(resp
            .opportunities
            .iter()
            .any(|o| o.opportunity_type == "frequently_repeated_commands"));
        assert!(resp
            .opportunities
            .iter()
            .any(|o| o.opportunity_type == "repeated_environment_errors"));
        assert!(resp
            .opportunities
            .iter()
            .any(|o| o.opportunity_type == "repeated_interruption_resumption"));
        assert!(resp
            .opportunities
            .iter()
            .any(|o| o.opportunity_type == "evaluation_environment_candidate"));
        // Sections only include supported ones.
        for sec in &resp.sections {
            assert!(resp.opportunities.iter().any(|o| o.section == sec.key));
        }
        // Project filter scopes patterns.
        let filtered = get_opportunities(
            &conn,
            &range,
            &OpportunityFilter {
                project_id: Some(2),
                source: None,
            },
        )
        .unwrap();
        assert!(filtered
            .opportunities
            .iter()
            .all(|o| o.project_id == Some(2) || o.project_id.is_none()));
        assert!(!filtered
            .opportunities
            .iter()
            .any(|o| o.opportunity_type == "repeated_file_reads_across_sessions"));
    }
}
