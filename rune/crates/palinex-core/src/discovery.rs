use anyhow::Result;
use chrono::Utc;
use directories::BaseDirs;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use std::path::{Path, PathBuf};

use crate::config::{expand_tilde, AppConfig};

#[derive(Debug, Clone, Serialize)]
pub struct DiscoveredSource {
    pub name: String,
    pub display_name: String,
    pub root_path: PathBuf,
    /// The folders that exist: the one of this system, and those in WSL.
    pub roots: Vec<PathBuf>,
    pub detected: bool,
}

pub const SOURCE_NAMES: &[(&str, &str)] = &[
    ("claude_code", "Claude Code"),
    ("codex_cli", "Codex CLI"),
    ("opencode", "OpenCode"),
    ("gemini_cli", "Gemini CLI"),
    ("antigravity", "Antigravity (Gemini)"),
    ("pi", "Pi Coding Agent"),
    ("deepseek_dsh", "DeepSeek Harness (dsh)"),
    ("copilot_cli", "GitHub Copilot CLI"),
    ("hermes", "Hermes Agent"),
    ("cursor", "Cursor IDE"),
    ("mistral_vibe", "Mistral Vibe"),
];

pub fn display_name_for(name: &str) -> String {
    SOURCE_NAMES
        .iter()
        .find(|(id, _)| *id == name)
        .map(|(_, label)| (*label).to_string())
        .unwrap_or_else(|| name.to_string())
}

pub fn home_dir() -> Option<PathBuf> {
    if let Ok(h) = std::env::var("HOME") {
        if !h.trim().is_empty() {
            return Some(PathBuf::from(h));
        }
    }
    if let Ok(h) = std::env::var("USERPROFILE") {
        if !h.trim().is_empty() {
            return Some(PathBuf::from(h));
        }
    }
    BaseDirs::new().map(|b| b.home_dir().to_path_buf())
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var(key)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .map(|v| expand_tilde(&v))
}

fn push_unique(list: &mut Vec<PathBuf>, path: PathBuf) {
    if !list.iter().any(|p| p == &path) {
        list.push(path);
    }
}

/// `own` is false for a home folder in WSL. The variables of this system do not
/// apply there.
fn default_candidates(name: &str, home: &Path, own: bool) -> Vec<PathBuf> {
    let env_path = |key: &str| own.then(|| env_path(key)).flatten();
    let mut out = Vec::new();
    match name {
        "claude_code" => {
            push_unique(&mut out, home.join(".claude").join("projects"));
        }
        "codex_cli" => {
            push_unique(&mut out, home.join(".codex").join("sessions"));
        }
        "opencode" => {
            if let Some(xdg) = env_path("XDG_DATA_HOME") {
                push_unique(&mut out, xdg.join("opencode").join("opencode.db"));
            }
            push_unique(
                &mut out,
                home.join(".local")
                    .join("share")
                    .join("opencode")
                    .join("opencode.db"),
            );
            if let Some(local) = env_path("LOCALAPPDATA") {
                push_unique(&mut out, local.join("opencode").join("opencode.db"));
            }
        }
        "gemini_cli" => {
            if let Some(h) = env_path("GEMINI_CLI_HOME") {
                push_unique(&mut out, h.join("tmp"));
            }
            push_unique(&mut out, home.join(".gemini").join("tmp"));
        }
        "antigravity" => {
            if let Some(dir) = env_path("ANTIGRAVITY_BRAIN_DIR") {
                push_unique(&mut out, dir);
            }
            // Any of them leads to the others, which are next to it.
            for app in ["antigravity", "antigravity-cli", "antigravity-ide"] {
                push_unique(&mut out, home.join(".gemini").join(app).join("brain"));
            }
        }
        "pi" => {
            if let Some(dir) = env_path("PI_CODING_AGENT_DIR") {
                push_unique(&mut out, dir.join("sessions"));
            }
            push_unique(&mut out, home.join(".pi").join("agent").join("sessions"));
        }
        "deepseek_dsh" => {
            if let Some(dir) = env_path("DSH_SESSIONS_DIR") {
                push_unique(&mut out, dir);
            }
            if let Some(home_dsh) = env_path("DSH_HOME") {
                push_unique(&mut out, home_dsh.join("sessions"));
                push_unique(&mut out, home_dsh);
            }
            push_unique(&mut out, home.join(".dsh").join("sessions"));
            push_unique(&mut out, home.join(".dsh").join("session-query.sqlite"));
            push_unique(&mut out, home.join(".dsh"));
            for cfg_path in [
                home.join(".dsh").join("config.yaml"),
                home.join(".config").join("dsh").join("config.yaml"),
            ] {
                for extra in own.then(|| dsh_yaml_paths(&cfg_path)).into_iter().flatten() {
                    push_unique(&mut out, extra);
                }
            }
        }
        "copilot_cli" => {
            push_unique(&mut out, home.join(".copilot").join("session-state"));
        }
        "mistral_vibe" => {
            if let Some(h) = env_path("VIBE_HOME") {
                push_unique(&mut out, h.join("logs").join("session"));
            }
            push_unique(&mut out, home.join(".vibe").join("logs").join("session"));
        }
        "hermes" => {
            if let Some(h) = env_path("HERMES_HOME") {
                push_unique(&mut out, h);
            }
            push_unique(&mut out, home.join(".hermes"));
            if let Some(local) = env_path("LOCALAPPDATA") {
                push_unique(&mut out, local.join("hermes"));
            }
        }
        "cursor" => {
            if cfg!(target_os = "windows") {
                if let Some(appdata) = env_path("APPDATA") {
                    push_unique(&mut out, appdata.join("Cursor").join("User"));
                }
            }
            if cfg!(target_os = "macos") {
                push_unique(
                    &mut out,
                    home.join("Library")
                        .join("Application Support")
                        .join("Cursor")
                        .join("User"),
                );
            }
            if let Some(xdg) = env_path("XDG_CONFIG_HOME") {
                push_unique(&mut out, xdg.join("Cursor").join("User"));
            }
            push_unique(&mut out, home.join(".config").join("Cursor").join("User"));
            // Cross-platform fallbacks for tests / unusual installs.
            if let Some(appdata) = env_path("APPDATA") {
                push_unique(&mut out, appdata.join("Cursor").join("User"));
            }
            push_unique(
                &mut out,
                home.join("Library")
                    .join("Application Support")
                    .join("Cursor")
                    .join("User"),
            );
        }
        _ => {}
    }
    out
}

fn dsh_yaml_paths(path: &Path) -> Vec<PathBuf> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim().trim_starting_dashes();
        if key != "root" && key != "path" && key != "dir" && key != "directory" {
            continue;
        }
        let value = value
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .split(" #")
            .next()
            .unwrap_or("")
            .trim();
        if value.is_empty() || value.starts_with('{') || value.starts_with('[') {
            continue;
        }
        let expanded = expand_tilde(value);
        if expanded.is_absolute() {
            out.push(expanded);
        }
    }
    out
}

trait TrimDashes {
    fn trim_starting_dashes(&self) -> &str;
}

impl TrimDashes for str {
    fn trim_starting_dashes(&self) -> &str {
        self.trim_start_matches('-').trim()
    }
}

/// The sources of this system and of WSL, for a scan. Call `wsl::scan_ended`
/// after it.
pub fn discover_sources(cfg: &AppConfig) -> Vec<DiscoveredSource> {
    find_sources(cfg, &crate::wsl::homes(&cfg.wsl))
}

/// Only the sources of this system. Palinex does not watch WSL: Windows
/// reports no changes there, and each look could keep a distro awake.
pub fn local_sources(cfg: &AppConfig) -> Vec<DiscoveredSource> {
    let mut sources = find_sources(cfg, &[]);
    sources.retain(|s| crate::wsl::distro_of(&s.root_path.to_string_lossy()).is_none());
    sources
}

fn find_sources(cfg: &AppConfig, wsl_homes: &[PathBuf]) -> Vec<DiscoveredSource> {
    let mut out = Vec::new();
    let Some(home) = home_dir() else {
        return out;
    };

    for (name, label) in SOURCE_NAMES {
        let custom = cfg.expanded_paths(name);
        let candidates = if custom.is_empty() {
            default_candidates(name, &home, true)
        } else {
            custom
        };
        if candidates.is_empty() {
            continue;
        }
        let enabled = cfg.is_enabled(name);
        let first_existing = |list: &[PathBuf]| {
            list.iter()
                .find(|p| !crate::wsl::asleep(p) && p.exists())
                .cloned()
        };
        let mut roots: Vec<PathBuf> = first_existing(&candidates).into_iter().collect();
        let selected = roots.first().unwrap_or(&candidates[0]).clone();
        for home in wsl_homes {
            if let Some(root) = first_existing(&default_candidates(name, home, false)) {
                push_unique(&mut roots, root);
            }
        }
        let detected = enabled && !roots.is_empty();

        out.push(DiscoveredSource {
            name: (*name).to_string(),
            display_name: (*label).to_string(),
            root_path: selected,
            roots,
            detected,
        });
    }

    out
}

/// Record where each source lives. The scan time is set separately, when a
/// source has finished, so it never claims data that is not indexed yet.
/// A source with more than one folder has one per line. The folder of a stopped
/// WSL distro stays in the list, because its sessions stay too.
pub fn upsert_sources(conn: &Connection, sources: &[DiscoveredSource]) -> Result<()> {
    for src in sources {
        let known: Option<String> = conn
            .query_row(
                "SELECT root_path FROM sources WHERE name = ?1",
                [&src.name],
                |r| r.get(0),
            )
            .optional()?;
        let mut folders = src.roots.clone();
        for line in known.iter().flat_map(|paths| paths.lines()) {
            let line = Path::new(line);
            if crate::wsl::asleep(line) {
                push_unique(&mut folders, line.to_path_buf());
            }
        }
        let detected = src.detected || !folders.is_empty();
        if folders.is_empty() {
            folders.push(src.root_path.clone());
        }
        let folders: Vec<_> = folders.iter().map(|p| p.to_string_lossy()).collect();
        conn.execute(
            "INSERT INTO sources (name, root_path, detected)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(name) DO UPDATE SET
               root_path = excluded.root_path,
               detected = excluded.detected",
            params![src.name, folders.join("\n"), detected as i64],
        )?;
    }
    Ok(())
}

/// Ensure a project row exists for a discovered working directory, reading manifests when present.
pub fn upsert_project_for_cwd(conn: &Connection, cwd: &str) -> Result<Option<i64>> {
    let trimmed = cwd.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }

    let root = normalize_project_root(Path::new(trimmed));
    let root_str = root.to_string_lossy().replace('\\', "/");
    let now = Utc::now().to_rfc3339();

    if let Some(existing_id) = find_project_by_root(conn, &root_str)? {
        return Ok(Some(existing_id));
    }

    let name = root
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| root_str.clone());
    let git_remote = extract_git_remote(&root);

    // A moved or renamed local checkout with the same git remote and a missing
    // old location reuses the existing project row instead of splitting history.
    if let Some(ref remote) = git_remote {
        if let Some((existing_id, old_root)) = conn
            .query_row(
                "SELECT id, root_path FROM projects WHERE git_remote = ?1 ORDER BY id LIMIT 1",
                params![remote],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?
        {
            let old_root = Path::new(&old_root);
            if !crate::wsl::asleep(old_root) && !old_root.exists() {
                conn.execute(
                    "UPDATE projects SET name = ?1, root_path = ?2, updated_at = ?3 WHERE id = ?4",
                    params![name, root_str, now, existing_id],
                )?;
                return Ok(Some(existing_id));
            }
        }
    }

    let (primary_language, manifests, has_agents_md, has_claude_md) = inspect_manifests(&root);
    let manifests_json = serde_json::to_string(&manifests).unwrap_or_else(|_| "[]".to_string());

    conn.execute(
        "INSERT INTO projects (name, root_path, git_remote, primary_language, manifests_json, has_agents_md, has_claude_md, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(root_path) DO UPDATE SET updated_at = excluded.updated_at",
        params![
            name,
            root_str,
            git_remote,
            primary_language,
            manifests_json,
            if has_agents_md { 1 } else { 0 },
            if has_claude_md { 1 } else { 0 },
            now,
            now
        ],
    )?;

    let id = find_project_by_root(conn, &root_str)?
        .ok_or_else(|| anyhow::anyhow!("failed to read inserted project row"))?;
    Ok(Some(id))
}

fn find_project_by_root(conn: &Connection, root_str: &str) -> Result<Option<i64>> {
    let normalized = root_str.replace('\\', "/");
    let sql = if cfg!(windows) {
        "SELECT id FROM projects WHERE REPLACE(root_path, '\\', '/') = ?1 COLLATE NOCASE LIMIT 1"
    } else {
        "SELECT id FROM projects WHERE REPLACE(root_path, '\\', '/') = ?1 LIMIT 1"
    };
    let id = conn
        .query_row(sql, params![normalized], |row| row.get::<_, i64>(0))
        .optional()?;
    Ok(id)
}

pub fn normalize_project_root(path: &Path) -> PathBuf {
    let cleaned = clean_path(path);
    if crate::wsl::asleep(&cleaned) || !cleaned.exists() {
        return cleaned;
    }
    let canonical = std::fs::canonicalize(&cleaned)
        .map(|p| strip_verbatim_prefix(&p))
        .unwrap_or_else(|_| cleaned.clone());
    let mut cur = canonical.clone();
    for _ in 0..8 {
        if cur.join(".git").exists() {
            if let Some(worktree_root) = resolve_worktree_root(&cur) {
                return worktree_root;
            }
            return cur;
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent.to_path_buf();
    }
    canonical
}

fn clean_path(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    let trimmed = raw.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        path.to_path_buf()
    } else {
        PathBuf::from(std::ffi::OsString::from(trimmed))
    }
}

pub(crate) fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(share) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{share}"))
    } else if let Some(stripped) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path.to_path_buf()
    }
}

/// The folder that a `gitdir:` line in `root` names.
pub(crate) fn linked_git_folder(root: &Path, target: &str) -> PathBuf {
    match crate::wsl::windows_path(&root.to_string_lossy(), target) {
        Some(path) => PathBuf::from(path),
        // `join` keeps a full path as it is.
        None => root.join(target),
    }
}

/// Branch and commit that a folder has checked out now. Reads the files of
/// git, because starting `git` for each session is slow.
pub fn read_git_head(folder: &Path) -> Option<(Option<String>, Option<String>)> {
    let root = folder.ancestors().find(|dir| dir.join(".git").exists())?;
    let dotgit = root.join(".git");
    let gitdir = if dotgit.is_dir() {
        dotgit
    } else {
        let text = std::fs::read_to_string(&dotgit).ok()?;
        linked_git_folder(root, text.trim().strip_prefix("gitdir:")?.trim())
    };
    let head = std::fs::read_to_string(gitdir.join("HEAD")).ok()?;
    let Some(name) = head.trim().strip_prefix("ref: ") else {
        return Some((None, Some(head.trim().to_string())));
    };
    // A worktree keeps its branches in the main repository.
    let common = match std::fs::read_to_string(gitdir.join("commondir")) {
        Ok(path) => gitdir.join(path.trim()),
        Err(_) => gitdir,
    };
    let commit = std::fs::read_to_string(common.join(name))
        .ok()
        .map(|text| text.trim().to_string())
        .or_else(|| {
            let packed = std::fs::read_to_string(common.join("packed-refs")).ok()?;
            packed
                .lines()
                .find_map(|line| line.strip_suffix(name)?.strip_suffix(' '))
                .map(str::to_string)
        });
    let branch = name.strip_prefix("refs/heads/").unwrap_or(name);
    Some((Some(branch.to_string()), commit))
}

fn resolve_worktree_root(root: &Path) -> Option<PathBuf> {
    let dotgit = root.join(".git");
    if dotgit.is_dir() {
        return None;
    }
    let text = std::fs::read_to_string(&dotgit).ok()?;
    let raw = text
        .lines()
        .find_map(|line| line.trim().strip_prefix("gitdir:"))
        .map(|s| s.trim())?;
    let gitdir = std::fs::canonicalize(linked_git_folder(root, raw)).ok()?;
    let gitdir = strip_verbatim_prefix(&gitdir);
    if let Ok(common) = std::fs::read_to_string(gitdir.join("commondir")) {
        let common_path = gitdir.join(common.trim());
        if let Ok(common_dir) = std::fs::canonicalize(common_path) {
            let common_dir = strip_verbatim_prefix(&common_dir);
            if common_dir.file_name().and_then(|s| s.to_str()) == Some(".git") {
                if let Some(parent) = common_dir.parent() {
                    return Some(parent.to_path_buf());
                }
            }
        }
    }
    let components: Vec<_> = gitdir.components().collect();
    for (idx, comp) in components.iter().enumerate() {
        if comp.as_os_str() == ".git"
            && components
                .get(idx + 1)
                .map(|c| c.as_os_str() == "worktrees")
                .unwrap_or(false)
        {
            let main_root: PathBuf = components[..idx].iter().collect();
            if !main_root.as_os_str().is_empty() {
                return Some(main_root);
            }
        }
    }
    None
}

#[derive(Debug, Default, Serialize)]
pub struct ProjectIdentitySummary {
    pub raw_projects: i64,
    pub canonical_projects: i64,
    pub merged_projects: i64,
    pub worktree_merged: i64,
    pub path_collisions: i64,
    pub moved_merged: i64,
    pub unresolved_worktrees: i64,
}

pub fn canonical_path_key(raw: &str) -> (String, Option<String>, bool) {
    let mut path = raw.trim().replace('\\', "/");
    while path.contains("//") && !path.starts_with("//") {
        path = path.replace("//", "/");
    }
    let path = path.trim_end_matches('/').to_string();
    let key = if cfg!(windows) {
        path.to_lowercase()
    } else {
        path.clone()
    };
    if let Some(idx) = key.find("/.claude/worktrees/") {
        let parent = path[..idx].trim_end_matches('/').to_string();
        let parent_key = if cfg!(windows) {
            parent.to_lowercase()
        } else {
            parent
        };
        return (parent_key.clone(), Some(parent_key), true);
    }
    (key, None, false)
}

pub fn recompute_project_identities(conn: &mut Connection) -> Result<ProjectIdentitySummary> {
    let projects: Vec<(i64, String, Option<String>)> = {
        let mut stmt =
            conn.prepare("SELECT id, root_path, git_remote FROM projects ORDER BY id")?;
        let collected = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        collected
    };
    let now = Utc::now().to_rfc3339();
    let mut assignments: std::collections::BTreeMap<i64, (i64, String, String, f64, Option<i64>)> =
        std::collections::BTreeMap::new();
    let mut groups: std::collections::BTreeMap<String, Vec<(i64, bool)>> =
        std::collections::BTreeMap::new();
    for (id, root, _) in &projects {
        let (key, _, worktree) = canonical_path_key(root);
        groups.entry(key).or_default().push((*id, worktree));
    }
    for (key, members) in &groups {
        let rep = members
            .iter()
            .filter(|(_, wt)| !*wt)
            .map(|(id, _)| *id)
            .min()
            .unwrap_or_else(|| members.iter().map(|(id, _)| *id).min().unwrap_or(0));
        for (id, worktree) in members {
            let reason = if *id == rep {
                "canonical"
            } else if *worktree {
                "worktree_parent"
            } else {
                "path_normalized"
            };
            let confidence = if *id == rep {
                1.0
            } else if *worktree {
                0.95
            } else {
                1.0
            };
            assignments.insert(
                *id,
                (
                    rep,
                    key.clone(),
                    reason.to_string(),
                    confidence,
                    if *worktree { Some(rep) } else { None },
                ),
            );
        }
    }

    // Moved checkouts: reuse an existing project identity only when exactly one
    // of the same-remote paths exists on disk and the other path is missing.
    let mut by_remote: std::collections::BTreeMap<String, Vec<i64>> =
        std::collections::BTreeMap::new();
    for (id, _, remote) in &projects {
        if let Some(remote) = remote.as_deref().filter(|r| !r.trim().is_empty()) {
            by_remote.entry(remote.to_string()).or_default().push(*id);
        }
    }
    for ids in by_remote.values() {
        if ids.len() < 2 {
            continue;
        }
        let mut existing = Vec::new();
        let mut missing = Vec::new();
        for id in ids {
            let root = projects
                .iter()
                .find(|(p, _, _)| p == id)
                .map(|(_, r, _)| r.clone());
            if let Some(root) = root {
                let root = Path::new(&root);
                if crate::wsl::asleep(root) {
                    continue;
                }
                if root.exists() {
                    existing.push(*id);
                } else {
                    missing.push(*id);
                }
            }
        }
        if existing.len() == 1 {
            let target = existing[0];
            let target_assignment = assignments.get(&target).cloned();
            if let Some((canonical, key, _, _, _)) = target_assignment {
                for id in missing {
                    if let Some(entry) = assignments.get_mut(&id) {
                        if entry.0 == id {
                            *entry = (
                                canonical,
                                key.clone(),
                                "git_remote_moved".to_string(),
                                0.9,
                                None,
                            );
                        }
                    }
                }
            }
        }
    }

    let tx = conn.transaction()?;
    tx.execute("DELETE FROM project_identity", [])?;
    tx.execute("DELETE FROM project_path_aliases", [])?;
    let mut summary = ProjectIdentitySummary {
        raw_projects: projects.len() as i64,
        ..Default::default()
    };
    let mut canonical_ids: std::collections::BTreeSet<i64> = std::collections::BTreeSet::new();
    for (id, root, _) in &projects {
        let Some((canonical, key, reason, confidence, worktree_parent)) = assignments.get(id)
        else {
            continue;
        };
        canonical_ids.insert(*canonical);
        if *id != *canonical {
            summary.merged_projects += 1;
            match reason.as_str() {
                "worktree_parent" => summary.worktree_merged += 1,
                "path_normalized" => summary.path_collisions += 1,
                "git_remote_moved" => summary.moved_merged += 1,
                _ => {}
            }
        }
        if reason == "worktree_parent" && *id == *canonical {
            summary.unresolved_worktrees += 1;
        }
        tx.execute(
            "INSERT INTO project_identity (
                project_id, canonical_project_id, canonical_key, identity_reason,
                identity_confidence, worktree_parent_id, updated_at
             ) VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![id, canonical, key, reason, confidence, worktree_parent, now],
        )?;
        tx.execute(
            "INSERT INTO project_path_aliases (
                alias_path, project_id, canonical_project_id, alias_reason, created_at
             ) VALUES (?1,?2,?3,?4,?5)
             ON CONFLICT(alias_path) DO UPDATE SET
                project_id = excluded.project_id,
                canonical_project_id = excluded.canonical_project_id,
                alias_reason = excluded.alias_reason,
                created_at = excluded.created_at",
            params![root.replace('\\', "/"), id, canonical, reason, now],
        )?;
    }
    summary.canonical_projects = canonical_ids.len() as i64;
    tx.commit()?;
    Ok(summary)
}

pub fn get_project_identity_summary(conn: &Connection) -> Result<ProjectIdentitySummary> {
    let raw_projects: i64 = conn.query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))?;
    let canonical_projects: i64 = conn.query_row(
        "SELECT COUNT(DISTINCT canonical_project_id) FROM project_identity",
        [],
        |r| r.get(0),
    )?;
    let merged_projects: i64 = conn.query_row(
        "SELECT COUNT(*) FROM project_identity WHERE project_id != canonical_project_id",
        [],
        |r| r.get(0),
    )?;
    let worktree_merged: i64 = conn.query_row(
        "SELECT COUNT(*) FROM project_identity WHERE identity_reason = 'worktree_parent' AND project_id != canonical_project_id",
        [],
        |r| r.get(0),
    )?;
    let path_collisions: i64 = conn.query_row(
        "SELECT COUNT(*) FROM project_identity WHERE identity_reason = 'path_normalized' AND project_id != canonical_project_id",
        [],
        |r| r.get(0),
    )?;
    let moved_merged: i64 = conn.query_row(
        "SELECT COUNT(*) FROM project_identity WHERE identity_reason = 'git_remote_moved' AND project_id != canonical_project_id",
        [],
        |r| r.get(0),
    )?;
    let unresolved_worktrees: i64 = conn.query_row(
        "SELECT COUNT(*) FROM project_identity WHERE identity_reason = 'worktree_parent' AND project_id = canonical_project_id",
        [],
        |r| r.get(0),
    )?;
    Ok(ProjectIdentitySummary {
        raw_projects,
        canonical_projects,
        merged_projects,
        worktree_merged,
        path_collisions,
        moved_merged,
        unresolved_worktrees,
    })
}

pub fn extract_git_remote(root: &Path) -> Option<String> {
    if crate::wsl::asleep(root) {
        return None;
    }
    let dotgit = root.join(".git");
    let gitdir = if dotgit.is_dir() {
        dotgit
    } else {
        let text = std::fs::read_to_string(&dotgit).ok()?;
        let raw = text
            .lines()
            .find_map(|line| line.trim().strip_prefix("gitdir:"))
            .map(|s| s.trim())?;
        let p = std::fs::canonicalize(linked_git_folder(root, raw)).ok()?;
        strip_verbatim_prefix(&p)
    };
    let config_path = if gitdir.join("config").exists() {
        gitdir.join("config")
    } else if let Ok(common) = std::fs::read_to_string(gitdir.join("commondir")) {
        let common_dir = std::fs::canonicalize(gitdir.join(common.trim())).ok()?;
        let common_dir = strip_verbatim_prefix(&common_dir);
        common_dir.join("config")
    } else {
        return None;
    };
    let config = std::fs::read_to_string(config_path).ok()?;
    let mut in_remote = false;
    let mut is_origin = false;
    let mut first_url: Option<String> = None;
    let mut origin_url: Option<String> = None;
    for line in config.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_remote = trimmed.starts_with("[remote ");
            is_origin = trimmed.starts_with("[remote \"origin\"]")
                || trimmed.starts_with("[remote 'origin']");
            continue;
        }
        if !in_remote {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            if key.trim().eq_ignore_ascii_case("url") {
                let value = value.trim().trim_matches('"').to_string();
                if value.is_empty() {
                    continue;
                }
                if first_url.is_none() {
                    first_url = Some(value.clone());
                }
                if is_origin {
                    origin_url = Some(value);
                }
            }
        }
    }
    origin_url.or(first_url)
}

fn inspect_manifests(root: &Path) -> (Option<String>, Vec<String>, bool, bool) {
    let mut manifests = Vec::new();
    let mut lang: Option<String> = None;

    if crate::wsl::asleep(root) || !root.exists() {
        return (None, manifests, false, false);
    }

    let checks = [
        ("Cargo.toml", Some("Rust")),
        ("package.json", Some("TypeScript/JS")),
        ("pyproject.toml", Some("Python")),
        ("requirements.txt", Some("Python")),
        ("go.mod", Some("Go")),
        ("pom.xml", Some("Java")),
        ("build.gradle", Some("Java/Kotlin")),
        ("Dockerfile", None),
        ("docker-compose.yml", None),
        ("AGENTS.md", None),
        ("CLAUDE.md", None),
        ("README.md", None),
    ];

    for (file, inferred_lang) in checks {
        if root.join(file).exists() {
            manifests.push(file.to_string());
            if lang.is_none() {
                if let Some(l) = inferred_lang {
                    lang = Some(l.to_string());
                }
            }
        }
    }

    let has_agents = root.join("AGENTS.md").exists();
    let has_claude = root.join("CLAUDE.md").exists();

    (lang, manifests, has_agents, has_claude)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::test_support::memory_db;

    #[test]
    fn long_paths_of_windows_become_usual_paths() {
        let strip = |path: &str| strip_verbatim_prefix(Path::new(path));
        assert_eq!(strip(r"\\?\C:\work"), Path::new(r"C:\work"));
        assert_eq!(
            strip(r"\\?\UNC\wsl.localhost\Ubuntu\home"),
            Path::new(r"\\wsl.localhost\Ubuntu\home")
        );
    }

    #[test]
    fn a_worktree_in_wsl_names_its_git_folder_with_a_linux_path() {
        let root = Path::new(r"\\wsl.localhost\Ubuntu\home\ann\fix");
        let folder = linked_git_folder(root, "/home/ann/app/.git/worktrees/fix");
        assert_eq!(
            folder.to_string_lossy().replace('\\', "/"),
            "//wsl.localhost/Ubuntu/home/ann/app/.git/worktrees/fix"
        );
    }

    #[test]
    fn reads_the_checked_out_branch_and_commit() {
        let base = std::env::temp_dir().join(format!("palinex_git_head_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let write = |path: &str, text: &str| {
            let path = base.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let head = |branch: Option<&str>, commit: Option<&str>| {
            Some((branch.map(str::to_string), commit.map(str::to_string)))
        };
        write("repo/.git/HEAD", "ref: refs/heads/feature/x\n");
        write("repo/.git/refs/heads/feature/x", "aaa\n");
        write("repo/sub/file", "");
        let repo = base.join("repo");
        assert_eq!(
            read_git_head(&repo.join("sub")),
            head(Some("feature/x"), Some("aaa"))
        );

        write("repo/.git/HEAD", "ref: refs/heads/main\n");
        write(
            "repo/.git/packed-refs",
            "# pack-refs\nbbb refs/heads/main\n",
        );
        assert_eq!(read_git_head(&repo), head(Some("main"), Some("bbb")));

        write("repo/.git/HEAD", "ccc\n");
        assert_eq!(read_git_head(&repo), head(None, Some("ccc")));

        write("tree/.git", "gitdir: ../repo/.git/worktrees/tree\n");
        write("repo/.git/worktrees/tree/HEAD", "ref: refs/heads/main\n");
        write("repo/.git/worktrees/tree/commondir", "../..\n");
        assert_eq!(
            read_git_head(&base.join("tree")),
            head(Some("main"), Some("bbb"))
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn normalizes_project_root_and_avoids_duplicate_paths() {
        let base = std::env::temp_dir().join(format!("palinex_disc_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        let conn = memory_db();
        let id1 = upsert_project_for_cwd(&conn, &repo.join("sub").to_string_lossy())
            .unwrap()
            .unwrap();
        let with_slash = format!("{}/", repo.to_string_lossy());
        let id2 = upsert_project_for_cwd(&conn, &with_slash).unwrap().unwrap();
        assert_eq!(id1, id2);
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
        let root: String = conn
            .query_row(
                "SELECT root_path FROM projects WHERE id = ?1",
                params![id1],
                |r| r.get(0),
            )
            .unwrap();
        assert!(!root.ends_with('/'));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn resolves_worktree_gitdir_to_main_repository() {
        let base = std::env::temp_dir().join(format!("palinex_wt_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let main = base.join("main-repo");
        std::fs::create_dir_all(main.join(".git").join("worktrees").join("feature")).unwrap();
        let worktree = base.join("feature-wt");
        std::fs::create_dir_all(&worktree).unwrap();
        std::fs::write(
            worktree.join(".git"),
            format!(
                "gitdir: {}\n",
                main.join(".git")
                    .join("worktrees")
                    .join("feature")
                    .display()
            ),
        )
        .unwrap();
        std::fs::create_dir_all(main.join(".git").join("worktrees").join("feature")).unwrap();
        std::fs::write(
            main.join(".git")
                .join("worktrees")
                .join("feature")
                .join("commondir"),
            "../..\n",
        )
        .unwrap();
        let resolved = normalize_project_root(&worktree);
        assert_eq!(
            resolved.file_name().and_then(|s| s.to_str()),
            Some("main-repo")
        );
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn canonical_project_identity_merges_path_variants_and_worktrees() {
        let mut conn = memory_db();
        conn.execute_batch(
            "INSERT INTO projects (id,name,root_path,created_at,updated_at) VALUES
                (1,'repo','C:/Synthetic/Repo','2026-01-01','2026-01-01'),
                (2,'repo-alias','C:\\\\Synthetic\\\\Repo\\\\','2026-01-01','2026-01-01'),
                (3,'worktree','C:/Synthetic/Repo/.claude/worktrees/feature','2026-01-01','2026-01-01'),
                (4,'other','C:/Synthetic/Other','2026-01-01','2026-01-01'),
                (5,'other-alias','C:/Synthetic/Other/','2026-01-01','2026-01-01');",
        )
        .unwrap();
        let summary = recompute_project_identities(&mut conn).unwrap();
        assert_eq!(summary.raw_projects, 5);
        assert_eq!(summary.canonical_projects, 2);
        assert_eq!(summary.merged_projects, 3);
        assert_eq!(summary.worktree_merged, 1);
        assert_eq!(summary.path_collisions, 2);
        let canonical: i64 = conn
            .query_row(
                "SELECT canonical_project_id FROM project_identity WHERE project_id = 3",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(canonical, 1);
        let aliases: i64 = conn
            .query_row("SELECT COUNT(*) FROM project_path_aliases", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(aliases, 5);
    }

    #[test]
    fn extracts_git_remote_and_reuses_moved_project_row() {
        let base = std::env::temp_dir().join(format!("palinex_remote_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let old_repo = base.join("old-name");
        std::fs::create_dir_all(old_repo.join(".git")).unwrap();
        std::fs::write(
            old_repo.join(".git").join("config"),
            "[remote \"origin\"]\n\turl = https://example.invalid/synthetic/repo.git\n",
        )
        .unwrap();
        let conn = memory_db();
        let id1 = upsert_project_for_cwd(&conn, &old_repo.to_string_lossy())
            .unwrap()
            .unwrap();
        std::fs::remove_dir_all(&old_repo).unwrap();
        let new_repo = base.join("new-name");
        std::fs::create_dir_all(new_repo.join(".git")).unwrap();
        std::fs::write(
            new_repo.join(".git").join("config"),
            "[remote \"origin\"]\n\turl = https://example.invalid/synthetic/repo.git\n",
        )
        .unwrap();
        let id2 = upsert_project_for_cwd(&conn, &new_repo.to_string_lossy())
            .unwrap()
            .unwrap();
        assert_eq!(id1, id2);
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM projects", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
        let _ = std::fs::remove_dir_all(&base);
    }
}
