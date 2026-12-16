use anyhow::Result;
use chrono::Utc;
use directories::BaseDirs;
use rusqlite::{params, Connection};
use serde::Serialize;
use std::path::{Path, PathBuf};

use crate::config::{expand_tilde, AppConfig};

#[derive(Debug, Clone, Serialize)]
pub struct DiscoveredSource {
    pub name: String,
    pub display_name: String,
    pub root_path: PathBuf,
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

fn default_candidates(name: &str, home: &Path) -> Vec<PathBuf> {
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
            push_unique(
                &mut out,
                home.join(".gemini").join("antigravity").join("brain"),
            );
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
                for extra in dsh_yaml_paths(&cfg_path) {
                    push_unique(&mut out, extra);
                }
            }
        }
        "copilot_cli" => {
            push_unique(&mut out, home.join(".copilot").join("session-state"));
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

pub fn discover_sources(cfg: &AppConfig) -> Vec<DiscoveredSource> {
    let mut out = Vec::new();
    let Some(home) = home_dir() else {
        return out;
    };

    for (name, label) in SOURCE_NAMES {
        let custom = cfg.expanded_paths(name);
        let candidates = if custom.is_empty() {
            default_candidates(name, &home)
        } else {
            custom
        };
        if candidates.is_empty() {
            continue;
        }
        let enabled = cfg.is_enabled(name);
        let selected = candidates
            .iter()
            .find(|p| p.exists())
            .cloned()
            .unwrap_or_else(|| candidates[0].clone());
        let detected = enabled && candidates.iter().any(|p| p.exists());

        out.push(DiscoveredSource {
            name: (*name).to_string(),
            display_name: (*label).to_string(),
            root_path: selected,
            detected,
        });
    }

    out
}

pub fn upsert_sources(conn: &Connection, sources: &[DiscoveredSource]) -> Result<()> {
    let now = Utc::now().to_rfc3339();
    for src in sources {
        conn.execute(
            "INSERT INTO sources (name, root_path, detected, last_scanned_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(name) DO UPDATE SET
               root_path = excluded.root_path,
               detected = excluded.detected,
               last_scanned_at = excluded.last_scanned_at",
            params![
                src.name,
                src.root_path.to_string_lossy().to_string(),
                if src.detected { 1 } else { 0 },
                now
            ],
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
    let root_str = root.to_string_lossy().to_string();

    if let Ok(existing_id) = conn.query_row(
        "SELECT id FROM projects WHERE root_path = ?1",
        params![root_str],
        |row| row.get::<_, i64>(0),
    ) {
        return Ok(Some(existing_id));
    }

    let name = root
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| root_str.clone());

    let (primary_language, manifests, has_agents_md, has_claude_md) = inspect_manifests(&root);
    let manifests_json = serde_json::to_string(&manifests).unwrap_or_else(|_| "[]".to_string());
    let now = Utc::now().to_rfc3339();

    conn.execute(
        "INSERT INTO projects (name, root_path, primary_language, manifests_json, has_agents_md, has_claude_md, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
         ON CONFLICT(root_path) DO UPDATE SET updated_at = excluded.updated_at",
        params![
            name,
            root_str,
            primary_language,
            manifests_json,
            if has_agents_md { 1 } else { 0 },
            if has_claude_md { 1 } else { 0 },
            now,
            now
        ],
    )?;

    let id = conn.query_row(
        "SELECT id FROM projects WHERE root_path = ?1",
        params![root_str],
        |row| row.get::<_, i64>(0),
    )?;
    Ok(Some(id))
}

fn normalize_project_root(path: &Path) -> PathBuf {
    if !path.exists() {
        return path.to_path_buf();
    }
    let mut cur = path.to_path_buf();
    for _ in 0..6 {
        if cur.join(".git").exists() {
            return cur;
        }
        let Some(parent) = cur.parent() else {
            break;
        };
        cur = parent.to_path_buf();
    }
    path.to_path_buf()
}

fn inspect_manifests(root: &Path) -> (Option<String>, Vec<String>, bool, bool) {
    let mut manifests = Vec::new();
    let mut lang: Option<String> = None;

    if !root.exists() {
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
