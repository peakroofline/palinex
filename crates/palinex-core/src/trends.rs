//! Facts for the Trends page: what was used, how long agents worked, what was
//! committed and which files were changed.
//!
//! Reading every event takes seconds, so the facts of a session are stored and
//! rebuilt only when the session changes. Commits come from the git history of
//! the indexed projects, read after a scan. Nothing leaves this computer.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::activity::parse_timestamp_secs;
use crate::adapters::normalize_model_name;
use crate::model_catalog::{base_model, weights};

/// Raise this when the rules below change, to rebuild the stored facts.
const RULES: u32 = 1;
const DAY: i64 = 86_400;
/// A break longer than this counts as this much work. The same rule as
/// `activity::compute_activity_metrics`.
const BREAK_SECS: i64 = 120;
/// A single tool call, such as a build, can be silent for this long.
const LONG_CALL_SECS: i64 = 600;
/// A commit belongs to the agent that ran a commit command this close to it.
const COMMIT_WINDOW_SECS: i64 = 120;
/// Usage per hour is needed for the last 24 hours and the 24 hours before.
const HOURLY_SECS: i64 = 3 * DAY;

/// One message that the user wrote, and the work that followed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
struct Request {
    at: i64,
    model: String,
    secs: i64,
    tools: i64,
    failed: i64,
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
struct SessionFacts {
    requests: Vec<Request>,
    /// Times with activity, merged.
    spans: Vec<(i64, i64)>,
    /// Day, kind of file, number of edits.
    edits: Vec<(i64, String, i64)>,
    /// Time of a commit command, and the model that ran it.
    commit_commands: Vec<(i64, String)>,
    /// Commit hashes that git printed, and the model that saw them.
    commit_hashes: Vec<(String, String)>,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RepoFacts {
    name: String,
    projects: Vec<i64>,
    /// Hash and time.
    commits: Vec<(String, i64)>,
}

struct Event {
    at: Option<i64>,
    role: String,
    kind: String,
    model: Option<String>,
    tool: Option<String>,
    failed: bool,
    human: bool,
    content: String,
}

/// Messages that agents write in the name of the user.
fn is_automatic(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with('<')
        || [
            "The following is the Codex agent history",
            "Stop hook feedback",
            "Current runtime context.",
            "This session is being continued from",
            "[Request interrupted",
            "No files found",
            "No matches found",
            "The file ",
            "Evidence verified",
        ]
        .iter()
        .any(|start| text.starts_with(start))
}

fn is_edit_tool(tool: &str) -> bool {
    matches!(
        tool.to_ascii_lowercase().as_str(),
        "edit"
            | "write"
            | "multiedit"
            | "notebookedit"
            | "apply_patch"
            | "replace"
            | "search_replace"
            | "write_file"
            | "edit_file"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
    )
}

/// The files that an edit call names.
fn edited_files(content: &str) -> Vec<String> {
    const PATCH: [&str; 3] = ["*** Update File: ", "*** Add File: ", "*** Delete File: "];
    let patched: Vec<String> = content
        .split(['\n'])
        .flat_map(|line| line.split("\\n"))
        .filter_map(|line| PATCH.iter().find_map(|p| line.trim().strip_prefix(p)))
        .map(|path| path.trim().to_string())
        .collect();
    if !patched.is_empty() {
        return patched;
    }
    const KEYS: [&str; 9] = [
        "file_path",
        "filePath",
        "TargetFile",
        "AbsolutePath",
        "relativeWorkspacePath",
        "target_file",
        "notebook_path",
        "path",
        "Path",
    ];
    if let Ok(value) = serde_json::from_str::<Value>(content) {
        let found = KEYS.iter().find_map(|key| value.get(key)?.as_str());
        return found.map(str::to_string).into_iter().collect();
    }
    // Long calls are stored cut off, so they are not valid JSON.
    KEYS.iter()
        .find_map(|key| {
            let start = content.find(&format!("\"{key}\""))? + key.len() + 2;
            let rest = content[start..].trim_start().strip_prefix(':')?;
            let rest = rest.trim_start().strip_prefix('"')?;
            let end = rest
                .char_indices()
                .find(|(i, c)| *c == '"' && !rest[..*i].ends_with('\\'))?
                .0;
            Some(rest[..end].to_string())
        })
        .into_iter()
        .collect()
}

/// What kind of file this is, from its path only.
fn file_kind(path: &str) -> &'static str {
    let path = path.replace("\\\\", "/").replace('\\', "/").to_lowercase();
    let path = path.trim_matches(|c: char| c == '"' || c == '/' || c.is_whitespace());
    let mut folders: Vec<&str> = path.split('/').collect();
    let name = folders.pop().unwrap_or(path);
    if folders
        .iter()
        .any(|f| matches!(*f, "test" | "tests" | "__tests__" | "spec"))
        || name.starts_with("test_")
        || name.contains("_test.")
        || name.contains(".test.")
        || name.contains(".spec.")
    {
        return "Tests";
    }
    if name.starts_with("dockerfile") || name.starts_with(".env") || name.starts_with(".git") {
        return "Config";
    }
    match name.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("") {
        "md" | "mdx" | "txt" | "rst" | "docx" | "tex" | "pdf" => "Docs and notes",
        "html" | "css" | "scss" | "less" | "tsx" | "jsx" | "vue" | "svelte" | "svg" => "Interface",
        "ipynb" | "csv" | "tsv" | "parquet" | "sql" => "Data",
        "json" | "jsonl" | "toml" | "yaml" | "yml" | "lock" | "ini" | "cfg" | "xml" => "Config",
        "sh" | "ps1" | "bat" | "cmd" => "Scripts",
        "py" | "rs" | "ts" | "js" | "mjs" | "cjs" | "go" | "java" | "c" | "cc" | "cpp" | "h"
        | "hpp" | "cs" | "kt" | "rb" | "php" | "swift" | "dart" | "lua" | "scala" | "zig" => "Code",
        _ => "Other",
    }
}

/// Hashes from lines such as `[main 1a2b3c4] Fix the parser`.
fn printed_hashes(output: &str) -> Vec<String> {
    let mut hashes = Vec::new();
    for (start, _) in output.match_indices('[') {
        let Some((inside, after)) = output[start + 1..].split_once(']') else {
            break;
        };
        let Some((branch, hash)) = inside.rsplit_once(' ') else {
            continue;
        };
        if after.starts_with(' ')
            && inside.len() < 200
            && !branch.contains('\n')
            && (7..=40).contains(&hash.len())
            && hash.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            hashes.push(hash[..7].to_string());
        }
    }
    hashes
}

/// Activity of one session. Times that go backwards are ignored.
fn spans(times: impl Iterator<Item = i64>) -> Vec<(i64, i64)> {
    let mut out: Vec<(i64, i64)> = Vec::new();
    let mut last: Option<i64> = None;
    for at in times {
        let Some(before) = last else {
            last = Some(at);
            continue;
        };
        if at < before {
            continue;
        }
        let end = at.min(before + BREAK_SECS);
        if end > before {
            match out.last_mut() {
                Some(span) if span.1 == before => span.1 = end,
                _ => out.push((before, end)),
            }
        }
        last = Some(at);
    }
    out
}

fn session_facts(events: &[Event], main_model: &str) -> SessionFacts {
    let mut facts = SessionFacts {
        spans: spans(events.iter().filter_map(|e| e.at)),
        ..Default::default()
    };
    let mut edits: BTreeMap<(i64, &'static str), i64> = BTreeMap::new();
    let mut current: Option<Request> = None;
    let mut model = main_model.to_string();
    let mut last: Option<i64> = None;
    for event in events {
        if event.role == "assistant" {
            if let Some(name) = event.model.as_deref().and_then(normalize_model_name) {
                model = base_model(&name);
            }
        }
        if event.role == "user"
            && event.kind == "message"
            && event.human
            && !is_automatic(&event.content)
        {
            facts.requests.extend(current.take());
            if event.at.is_some() {
                last = event.at;
            }
            if let Some(at) = last {
                current = Some(Request {
                    at,
                    ..Default::default()
                });
            }
            continue;
        }
        if let Some(request) = current.as_mut() {
            if event.role == "assistant" && request.model.is_empty() {
                request.model = model.clone();
            }
            request.tools += i64::from(event.kind == "tool_use");
            request.failed += i64::from(event.failed && event.kind != "message");
            if let (Some(at), Some(before)) = (event.at, last) {
                let gap = at - before;
                request.secs += match gap {
                    ..=0 => 0,
                    1..=LONG_CALL_SECS => gap,
                    _ => BREAK_SECS,
                };
            }
        }
        if event.at.is_some() {
            last = event.at;
        }
        if event.kind == "tool_use" {
            let tool = event.tool.as_deref().unwrap_or("");
            if let Some(at) = event.at {
                if is_edit_tool(tool) {
                    for file in edited_files(&event.content) {
                        *edits
                            .entry((at.div_euclid(DAY), file_kind(&file)))
                            .or_default() += 1;
                    }
                } else if event.content.contains("git") && event.content.contains("commit") {
                    facts.commit_commands.push((at, model.clone()));
                }
            }
        } else if event.kind == "tool_result" {
            for hash in printed_hashes(&event.content) {
                facts.commit_hashes.push((hash, model.clone()));
            }
        }
    }
    facts.requests.extend(current);
    for request in &mut facts.requests {
        if request.model.is_empty() {
            request.model = main_model.to_string();
        }
    }
    // A message that nothing answered is not a request to an agent.
    facts.requests.retain(|r| r.secs > 0 || r.tools > 0);
    facts.edits = edits
        .into_iter()
        .map(|((day, kind), n)| (day, kind.to_string(), n))
        .collect();
    facts
}

fn load_events(conn: &Connection, session: &str) -> Result<Vec<Event>> {
    let mut stmt = conn.prepare_cached(
        "SELECT e.timestamp, e.role, e.event_type, e.model, e.tool_name, e.is_error,
                COALESCE(em.provenance, 'human') = 'human',
                CASE e.event_type
                    WHEN 'tool_use' THEN e.content
                    WHEN 'message' THEN substr(e.content, 1, 80)
                    WHEN 'tool_result' THEN
                        CASE WHEN instr(e.content, '] ') > 0 THEN substr(e.content, 1, 8000) END
                END
         FROM events e LEFT JOIN event_metadata em ON em.event_id = e.id
         WHERE e.session_id = ?1 ORDER BY e.seq, e.id",
    )?;
    let rows = stmt.query_map([session], |r| {
        Ok(Event {
            at: r
                .get::<_, Option<String>>(0)?
                .as_deref()
                .and_then(parse_timestamp_secs),
            role: r.get(1)?,
            kind: r.get(2)?,
            model: r.get(3)?,
            tool: r.get(4)?,
            failed: r.get::<_, i64>(5)? != 0,
            human: r.get(6)?,
            content: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A cheap mark of the source tables. Reading every event to compare each
/// session takes seconds, so it only happens when this mark changes.
fn source_stamp(conn: &Connection) -> Result<String> {
    let max_event: i64 =
        conn.query_row("SELECT COALESCE(MAX(id), 0) FROM events", [], |r| r.get(0))?;
    let (sessions, messages): (i64, i64) = conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(message_count), 0) FROM sessions",
        [],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(format!("{RULES}|{max_event}|{sessions}|{messages}"))
}

fn refresh_sessions(conn: &Connection) -> Result<()> {
    let source = source_stamp(conn)?;
    let stored_source: Option<String> = conn
        .query_row(
            "SELECT value FROM settings WHERE key = 'trend_source_stamp'",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if stored_source.as_deref() == Some(source.as_str()) {
        return Ok(());
    }
    let stored: HashMap<String, String> = conn
        .prepare("SELECT session_id, stamp FROM trend_sessions")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let current: Vec<(String, String)> = conn
        .prepare("SELECT session_id, COUNT(*), MAX(id) FROM main.events GROUP BY session_id")?
        .query_map([], |r| {
            let stamp = format!("{RULES}|{}|{}", r.get::<_, i64>(1)?, r.get::<_, i64>(2)?);
            Ok((r.get(0)?, stamp))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let stale: Vec<_> = current
        .iter()
        .filter(|(id, stamp)| stored.get(id) != Some(stamp))
        .collect();
    let alive: HashSet<&String> = current.iter().map(|(id, _)| id).collect();
    let gone: Vec<_> = stored.keys().filter(|id| !alive.contains(id)).collect();
    if stale.is_empty() && gone.is_empty() {
        conn.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('trend_source_stamp', ?1)",
            params![source],
        )?;
        return Ok(());
    }
    let mut built = Vec::new();
    for (id, stamp) in stale {
        let model: Option<String> = conn
            .query_row(
                "SELECT primary_model FROM main.sessions WHERE id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let model = base_model(model.as_deref().unwrap_or("unknown"));
        let facts = session_facts(&load_events(conn, id)?, &model);
        built.push((id, stamp, serde_json::to_string(&facts)?));
    }
    let tx = conn.unchecked_transaction()?;
    for (id, stamp, payload) in built {
        tx.execute(
            "INSERT OR REPLACE INTO trend_sessions (session_id, stamp, payload) VALUES (?1, ?2, ?3)",
            params![id, stamp, payload],
        )?;
    }
    for id in gone {
        tx.execute("DELETE FROM trend_sessions WHERE session_id = ?1", [id])?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES ('trend_source_stamp', ?1)",
        params![source],
    )?;
    tx.commit()?;
    Ok(())
}

// ---- git ----

/// The shared git folder of the repository that contains `root`, so that the
/// worktrees of one repository are read once.
fn git_folder(root: &Path) -> Option<PathBuf> {
    if crate::wsl::asleep(root) {
        return None;
    }
    let dot_git = root
        .ancestors()
        .map(|a| a.join(".git"))
        .find(|p| p.exists())?;
    if dot_git.is_dir() {
        return std::fs::canonicalize(dot_git).ok();
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let target = text.trim().strip_prefix("gitdir:")?.trim();
    let folder = crate::discovery::linked_git_folder(dot_git.parent()?, target);
    let shared = match std::fs::read_to_string(folder.join("commondir")) {
        Ok(common) => folder.join(common.trim()),
        Err(_) => folder,
    };
    std::fs::canonicalize(shared).ok()
}

fn git(folder: &Path, args: &[&str]) -> Option<String> {
    // Git does not accept the long-path form that Windows returns.
    let path = crate::discovery::strip_verbatim_prefix(folder);
    let path = path.display();
    let output = crate::process::command("git")
        .args([
            "-c",
            "log.showSignature=false",
            "-c",
            "core.fsmonitor=false",
        ])
        .arg(format!("--git-dir={path}"))
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_LAZY_FETCH", "1")
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

/// Commits by the user of this repository, on any branch.
fn own_commits(folder: &Path, email: &str) -> Option<Vec<(String, i64)>> {
    let log = git(
        folder,
        &[
            "log",
            "--all",
            "--no-merges",
            "--fixed-strings",
            &format!("--author=<{email}>"),
            "--format=%H %at %ae",
        ],
    )?;
    Some(
        log.lines()
            .filter_map(|line| {
                let mut parts = line.splitn(3, ' ');
                let hash = parts.next()?.get(..7)?.to_string();
                let at = parts.next()?.parse().ok()?;
                (parts.next()? == email).then_some((hash, at))
            })
            .collect(),
    )
}

fn refresh_repos(conn: &Connection) -> Result<()> {
    let roots: Vec<(i64, String)> = conn
        .prepare("SELECT id, root_path FROM projects")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut repos: BTreeMap<PathBuf, Vec<i64>> = BTreeMap::new();
    for (id, root) in roots {
        if let Some(folder) = git_folder(Path::new(&root)) {
            repos.entry(folder).or_default().push(id);
        }
    }
    let stored: HashMap<String, String> = conn
        .prepare("SELECT repo, stamp FROM trend_repos")?
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;

    let jobs = Mutex::new(repos.iter());
    let done = Mutex::new(Vec::new());
    let mut alive: HashSet<String> = HashSet::new();
    alive.extend(repos.keys().map(|p| p.to_string_lossy().into_owned()));
    std::thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| loop {
                let next = jobs.lock().unwrap().next();
                let Some((folder, projects)) = next else {
                    break;
                };
                let email = git(folder, &["config", "user.email"]).unwrap_or_default();
                let refs = git(folder, &["for-each-ref", "--format=%(objectname)"]);
                let (email, Some(refs)) = (email.trim(), refs) else {
                    continue;
                };
                if email.is_empty() {
                    continue;
                }
                let key = folder.to_string_lossy().into_owned();
                let digest = crate::provenance::content_hash(&format!("{email}{refs}"));
                let stamp = format!("{RULES}|{projects:?}|{}", digest.unwrap_or_default());
                if stored.get(&key) == Some(&stamp) {
                    continue;
                }
                let Some(commits) = own_commits(folder, email) else {
                    continue;
                };
                let home = match folder.file_name() {
                    Some(name) if name == ".git" => folder.parent().unwrap_or(folder),
                    _ => folder,
                };
                let name = home.file_name().unwrap_or_default().to_string_lossy();
                let facts = RepoFacts {
                    name: name.trim_end_matches(".git").to_string(),
                    projects: projects.clone(),
                    commits,
                };
                done.lock().unwrap().push((key, stamp, facts));
            });
        }
    });
    let tx = conn.unchecked_transaction()?;
    for (key, stamp, facts) in done.into_inner().unwrap() {
        tx.execute(
            "INSERT OR REPLACE INTO trend_repos (repo, stamp, payload) VALUES (?1, ?2, ?3)",
            params![key, stamp, serde_json::to_string(&facts)?],
        )?;
    }
    for key in stored.keys().filter(|key| !alive.contains(*key)) {
        let is_test_data = cfg!(debug_assertions) && key.starts_with("seed:");
        if is_test_data || crate::wsl::asleep(Path::new(key)) {
            continue;
        }
        tx.execute("DELETE FROM trend_repos WHERE repo = ?1", [key])?;
    }
    tx.execute(
        "INSERT OR REPLACE INTO settings (key, value) VALUES ('trend_repos_read', '1')",
        [],
    )?;
    tx.commit()?;
    Ok(())
}

/// Bring the stored facts up to date. Git history is read after a scan
/// (`with_git`), and once before the first use.
pub fn refresh(conn: &Connection, with_git: bool) -> Result<()> {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _guard = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    refresh_sessions(conn)?;
    let read_before = conn
        .query_row(
            "SELECT 1 FROM settings WHERE key = 'trend_repos_read'",
            [],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    if with_git || !read_before {
        refresh_repos(conn)?;
    }
    Ok(())
}

// ---- the answer ----

/// Seconds per hour in which at least one agent was active.
fn hours_at_work(mut spans: Vec<(i64, i64)>) -> BTreeMap<i64, i64> {
    let mut hours: BTreeMap<i64, i64> = BTreeMap::new();
    spans.sort_unstable();
    let mut covered = i64::MIN;
    for (start, end) in spans {
        let mut at = start.max(covered);
        while at < end {
            let hour = at.div_euclid(3600);
            let stop = end.min((hour + 1) * 3600);
            *hours.entry(hour).or_default() += stop - at;
            at = stop;
        }
        covered = covered.max(end);
    }
    hours
}

fn is_scratch(path: &str) -> bool {
    let path = path.replace('\\', "/").to_lowercase();
    ["/temp/", "/tmp/", "/scratch/", "/scratch-workspaces/"]
        .iter()
        .any(|part| path.contains(part))
}

type UsageRows = BTreeMap<(i64, String, String), i64>;

fn usage_rows(usage: UsageRows) -> Vec<Value> {
    usage
        .into_iter()
        .map(|((at, agent, model), tokens)| json!([at, agent, model, tokens]))
        .collect()
}

pub fn facts(conn: &Connection) -> Result<Value> {
    let now = chrono::Utc::now().timestamp();

    let mut daily = UsageRows::new();
    let mut stmt = conn.prepare(
        "SELECT m.day, s.source_name, m.model, SUM(m.input_tokens + m.output_tokens
                + m.cache_read_tokens + m.cache_write_tokens)
         FROM model_usage m JOIN sessions s ON s.id = m.session_id
         WHERE m.model != '<synthetic>' AND m.day >= '2020-01-01'
         GROUP BY 1, 2, 3",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let day: String = r.get(0)?;
        let (model, tokens): (String, i64) = (r.get(2)?, r.get(3)?);
        if let (Some(at), true) = (parse_timestamp_secs(&day), tokens > 0) {
            *daily
                .entry((at.div_euclid(DAY), r.get(1)?, base_model(&model)))
                .or_default() += tokens;
        }
    }

    let mut hourly = UsageRows::new();
    let since = chrono::DateTime::from_timestamp(now - HOURLY_SECS, 0)
        .unwrap_or_default()
        .format("%Y-%m-%dT%H:%M:%S")
        .to_string();
    let mut stmt = conn.prepare(
        "SELECT e.timestamp, s.source_name, COALESCE(e.model, s.primary_model, 'unknown'),
                e.input_tokens + e.output_tokens + e.cache_read_tokens + e.cache_write_tokens
         FROM events e JOIN sessions s ON s.id = e.session_id
         WHERE e.timestamp >= ?1
           AND e.input_tokens + e.output_tokens + e.cache_read_tokens + e.cache_write_tokens > 0",
    )?;
    let mut rows = stmt.query([since])?;
    while let Some(r) = rows.next()? {
        let at: String = r.get(0)?;
        let model: String = r.get(2)?;
        if let (Some(at), Some(model)) = (parse_timestamp_secs(&at), normalize_model_name(&model)) {
            *hourly
                .entry((at.div_euclid(3600), r.get(1)?, base_model(&model)))
                .or_default() += r.get::<_, i64>(3)?;
        }
    }

    let mut project_names: HashMap<i64, (i64, String)> = HashMap::new();
    let mut missing_folders = 0;
    let mut stmt = conn.prepare(
        "SELECT p.id, COALESCE(pi.canonical_project_id, p.id), p.root_path
         FROM projects p LEFT JOIN project_identity pi ON pi.project_id = p.id
         WHERE EXISTS (SELECT 1 FROM sessions s WHERE s.project_id = p.id)",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let root: String = r.get(2)?;
        let folder = Path::new(&root);
        missing_folders += i64::from(!crate::wsl::asleep(folder) && !folder.is_dir());
        project_names.insert(r.get(0)?, (r.get(1)?, root));
    }

    let mut requests: Vec<Value> = Vec::new();
    let mut all_spans: Vec<(i64, i64)> = Vec::new();
    let mut edits: BTreeMap<(i64, String, String), i64> = BTreeMap::new();
    let mut printed: HashMap<String, (String, String)> = HashMap::new();
    let mut commands: HashMap<i64, Vec<(i64, String, String)>> = HashMap::new();
    let mut stmt = conn.prepare(
        "SELECT s.source_name, s.project_id, t.payload
         FROM trend_sessions t JOIN sessions s ON s.id = t.session_id",
    )?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let agent: String = r.get(0)?;
        let project: Option<i64> = r.get(1)?;
        let facts: SessionFacts = serde_json::from_str(&r.get::<_, String>(2)?)?;
        for q in facts.requests {
            // Codex starts these itself to check an action.
            if q.model != "codex-auto-review" {
                requests.push(json!([q.at, agent, q.model, q.secs, q.tools, q.failed]));
            }
        }
        all_spans.extend(facts.spans);
        for (day, kind, n) in facts.edits {
            *edits.entry((day, kind, agent.clone())).or_default() += n;
        }
        for (hash, model) in facts.commit_hashes {
            printed.insert(hash, (agent.clone(), model));
        }
        if let Some(project) = project {
            let list = commands.entry(project).or_default();
            list.extend(
                facts
                    .commit_commands
                    .into_iter()
                    .map(|(at, model)| (at, agent.clone(), model)),
            );
        }
    }

    let mut commits: Vec<Value> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut stmt = conn.prepare("SELECT payload FROM trend_repos ORDER BY repo")?;
    let mut rows = stmt.query([])?;
    while let Some(r) = rows.next()? {
        let repo: RepoFacts = serde_json::from_str(&r.get::<_, String>(0)?)?;
        let visible: Vec<&(i64, String)> = repo
            .projects
            .iter()
            .filter_map(|id| project_names.get(id))
            .collect();
        if visible.is_empty() {
            continue;
        }
        let name = if visible.iter().all(|(_, root)| is_scratch(root)) {
            "Scratch folders".to_string()
        } else {
            repo.name
        };
        let nearby: Vec<_> = repo
            .projects
            .iter()
            .filter_map(|id| commands.get(id))
            .flatten()
            .collect();
        for (hash, at) in repo.commits {
            if !seen.insert(hash.clone()) {
                continue;
            }
            let by_hash = printed.get(&hash).cloned();
            let link = by_hash.or_else(|| {
                nearby
                    .iter()
                    .filter(|(ran, _, _)| (ran - at).abs() <= COMMIT_WINDOW_SECS)
                    .min_by_key(|(ran, _, _)| (ran - at).abs())
                    .map(|(_, agent, model)| (agent.clone(), model.clone()))
            });
            let (agent, model) = match link {
                Some((agent, model)) => (Some(agent), Some(model)),
                None => (None, None),
            };
            commits.push(json!([at, name, agent, model]));
        }
    }

    let models: BTreeMap<String, &'static str> = daily
        .keys()
        .chain(hourly.keys())
        .map(|(_, _, model)| (model.clone(), weights(model)))
        .collect();
    let edit_rows: Vec<Value> = edits
        .into_iter()
        .map(|((day, kind, agent), n)| json!([day, kind, agent, n]))
        .collect();
    Ok(json!({
        "now": now,
        "daily": usage_rows(daily),
        "hourly": usage_rows(hourly),
        "requests": requests,
        "work": hours_at_work(all_spans).into_iter().collect::<Vec<_>>(),
        "commits": commits,
        "edits": edit_rows,
        "models": models,
        "missing_folders": missing_folders,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn event(at: i64, role: &str, kind: &str, content: &str) -> Event {
        Event {
            at: Some(at),
            role: role.into(),
            kind: kind.into(),
            model: (role == "assistant").then(|| "claude-opus-5-5".to_string()),
            tool: (kind == "tool_use").then(|| "Bash".to_string()),
            failed: false,
            human: role == "user",
            content: content.into(),
        }
    }

    #[test]
    fn a_request_lasts_until_the_next_message() {
        let mut failed = event(130, "tool", "tool_result", "");
        failed.failed = true;
        let events = [
            event(100, "user", "message", "Fix the parser"),
            event(110, "assistant", "tool_use", "{}"),
            failed,
            // A build of five minutes is work; a night is a break.
            event(430, "assistant", "message", "Done"),
            event(40_430, "user", "message", "<system-reminder>be kind"),
            event(40_440, "user", "message", "Thanks, now the tests"),
            event(40_450, "assistant", "message", "Done"),
        ];
        let facts = session_facts(&events, "unknown");
        assert_eq!(facts.requests.len(), 2);
        let first = &facts.requests[0];
        assert_eq!((first.secs, first.tools, first.failed), (330 + 120, 1, 1));
        assert_eq!(first.model, "claude-opus-5-5");
        assert_eq!(facts.requests[1].secs, 10);
    }

    #[test]
    fn each_request_has_the_model_that_answered() {
        let mut answer = event(20, "assistant", "message", "ok");
        answer.model = Some("gemini-4-neon-medium".into());
        let events = [event(10, "user", "message", "go"), answer];
        let facts = session_facts(&events, "gemini-4-hydrogen");
        assert_eq!(facts.requests[0].model, "gemini-4-neon");
    }

    #[test]
    fn files_are_found_and_sorted_by_kind() {
        let files = |text: &str| edited_files(text);
        assert_eq!(files(r#"{"file_path":"C:\\a\\b.rs"}"#), ["C:\\a\\b.rs"]);
        assert_eq!(
            files(r#"{"filePath": "x/y.md","content":"cut of"#),
            ["x/y.md"]
        );
        assert_eq!(
            files("*** Begin Patch\n*** Update File: a.py\n@@\n*** Add File: b.css"),
            ["a.py", "b.css"]
        );
        assert!(files("{}").is_empty());
        for (path, kind) in [
            ("C:\\\\p\\\\src\\\\main.rs", "Code"),
            ("\"C:\\p\\page.tsx\"", "Interface"),
            ("tests/app.py", "Tests"),
            ("src/app.test.ts", "Tests"),
            ("contest/latest_run.py", "Code"),
            ("README.md", "Docs and notes"),
            (".gitignore", "Config"),
            ("Makefile", "Other"),
        ] {
            assert_eq!(file_kind(path), kind, "{path}");
        }
    }

    #[test]
    fn commit_hashes_come_from_git_output_only() {
        assert_eq!(
            printed_hashes("x\n[main (root-commit) 1a2b3c4d] Start\n 2 files"),
            ["1a2b3c4"]
        );
        assert_eq!(printed_hashes("[feat/x abcdef0] More"), ["abcdef0"]);
        assert!(printed_hashes("[ERROR 1234567]: no\n[a b] c [1234567] d").is_empty());
    }

    #[test]
    fn parallel_agents_count_once() {
        let work = hours_at_work(vec![(3500, 3700), (3550, 3650), (7300, 7310)]);
        assert_eq!(
            work.into_iter().collect::<Vec<_>>(),
            [(0, 100), (1, 100), (2, 10)]
        );
        assert_eq!(
            spans([0, 60, 50, 400, 410].into_iter()),
            [(0, 180), (400, 410)]
        );
    }

    #[test]
    fn commits_are_read_from_git_and_linked_to_the_agent() {
        let root = std::env::temp_dir().join(format!("palinex_trends_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let repo = root.join("parser");
        std::fs::create_dir_all(&repo).unwrap();
        let run = |args: &[&str], email: &str, at: &str| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=Me", "-c"])
                .arg(format!("user.email={email}"))
                .args(args)
                .env("GIT_AUTHOR_DATE", at)
                .env("GIT_COMMITTER_DATE", at)
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        };
        run(&["init", "-q"], "me@x.test", "");
        run(&["config", "user.email", "me@x.test"], "me@x.test", "");
        for (email, at) in [
            ("me@x.test", "2026-12-01T10:00:30Z"),
            ("me@x.test", "2026-12-02T10:00:00Z"),
            ("other@x.test", "2026-12-03T10:00:00Z"),
        ] {
            run(&["commit", "-q", "--allow-empty", "-m", "x"], email, at);
        }

        let db = crate::database::Database::open(&root.join("p.db")).unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO projects (id, name, root_path, created_at, updated_at)
             VALUES (1, 'parser', ?1, '', '')",
            [repo.to_string_lossy()],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO sessions (id, source_name, project_id, primary_model, started_at)
             VALUES ('s', 'claude_code', 1, 'claude-opus-5-5', '2026-12-01T10:00:00Z');
             INSERT INTO events (session_id, seq, timestamp, role, event_type, tool_name, content)
             VALUES ('s', 1, '2026-12-01T10:00:00Z', 'user', 'message', NULL, 'Commit it'),
                    ('s', 2, '2026-12-01T10:00:20Z', 'assistant', 'tool_use', 'Bash', '{\"command\":\"git commit -m x\"}');
             INSERT INTO model_usage (session_id, model, day, input_tokens)
             VALUES ('s', 'claude-opus-5-5', '2026-12-01', 10);",
        )
        .unwrap();
        refresh(&conn, true).unwrap();
        let facts = facts(&conn).unwrap();
        let mut commits = facts["commits"].as_array().unwrap().clone();
        commits.sort_by_key(|c| c[0].as_i64());
        assert_eq!(commits.len(), 2, "{facts}");
        assert_eq!(commits[0][2], "claude_code");
        assert_eq!(commits[0][3], "claude-opus-5-5");
        assert!(commits[1][2].is_null());
        assert_eq!(facts["requests"].as_array().unwrap().len(), 1);
        assert_eq!(facts["daily"][0][3], 10);
        assert_eq!(facts["models"]["claude-opus-5-5"], "closed");

        drop(conn);
        drop(db);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn refresh_reads_new_events_after_the_stamp_changes() {
        let root =
            std::env::temp_dir().join(format!("palinex_trends_stamp_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let db = crate::database::Database::open(&root.join("p.db")).unwrap();
        let conn = db.conn.lock().unwrap();
        conn.execute_batch(
            "INSERT INTO sessions (id, source_name, primary_model, started_at, message_count)
             VALUES ('s', 'claude_code', 'claude-opus-5-5', '2026-12-01T10:00:00Z', 2);
             INSERT INTO events (session_id, seq, timestamp, role, event_type, content)
             VALUES ('s', 1, '2026-12-01T10:00:00Z', 'user', 'message', 'First'),
                    ('s', 2, '2026-12-01T10:01:00Z', 'assistant', 'message', 'Done');",
        )
        .unwrap();
        refresh(&conn, false).unwrap();
        assert_eq!(
            facts(&conn).unwrap()["requests"].as_array().unwrap().len(),
            1
        );

        // No change: the stored stamp lets the next call skip the event scan.
        let stamp: String = conn
            .query_row(
                "SELECT value FROM settings WHERE key = 'trend_source_stamp'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stamp, source_stamp(&conn).unwrap());
        refresh(&conn, false).unwrap();
        assert_eq!(
            facts(&conn).unwrap()["requests"].as_array().unwrap().len(),
            1
        );

        conn.execute_batch(
            "UPDATE sessions SET message_count = 4 WHERE id = 's';
             INSERT INTO events (session_id, seq, timestamp, role, event_type, content)
             VALUES ('s', 3, '2026-12-01T10:02:00Z', 'user', 'message', 'Second'),
                    ('s', 4, '2026-12-01T10:03:00Z', 'assistant', 'message', 'Done');",
        )
        .unwrap();
        assert_ne!(stamp, source_stamp(&conn).unwrap());
        refresh(&conn, false).unwrap();
        assert_eq!(
            facts(&conn).unwrap()["requests"].as_array().unwrap().len(),
            2
        );

        drop(conn);
        drop(db);
        let _ = std::fs::remove_dir_all(&root);
    }
}
