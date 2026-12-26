//! The answers that several screens read. The cache keeps one copy for each
//! path and type, so screens that share the type also share the request.

use serde::Deserialize;

use crate::fmt;

/// `/api/status`: the agents, the scan and how the app is set up.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Status {
    pub version: String,
    pub db_path: String,
    pub openrouter_configured: bool,
    pub background_scan: Scan,
    pub sources: Vec<Source>,
    pub wsl: Vec<Distro>,
    pub agent_commands: Vec<AgentCommand>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Scan {
    pub scanning: bool,
    pub first_scan: bool,
    pub last_error: Option<String>,
}

/// One agent whose sessions Palinex can read.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Source {
    pub name: String,
    pub display_name: String,
    pub root_path: String,
    pub detected: bool,
    pub enabled: bool,
    pub sessions: i64,
    pub last_scanned_at: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Distro {
    pub name: String,
    pub running: bool,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct AgentCommand {
    pub agent: String,
    pub command: String,
    pub source: String,
}

/// One row of `/api/projects`.
#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub root_path: Option<String>,
    pub sessions: i64,
    pub total_tokens: f64,
    pub estimated_cost_usd: f64,
    pub last_active: Option<String>,
    pub primary_language: Option<String>,
}

impl Source {
    pub fn label(&self) -> &str {
        if self.display_name.is_empty() {
            &self.name
        } else {
            &self.display_name
        }
    }
}

impl Status {
    /// The name of an agent as people write it.
    pub fn label<'a>(&'a self, source: &'a str) -> &'a str {
        self.sources
            .iter()
            .find(|s| s.name == source)
            .map_or(source, Source::label)
    }

    pub fn scanning(&self) -> bool {
        self.background_scan.scanning
    }

    pub fn first_scan_running(&self) -> bool {
        self.scanning() && self.background_scan.first_scan
    }

    /// Why the last scan failed, unless one runs now.
    pub fn scan_error(&self) -> Option<&str> {
        let error = self.background_scan.last_error.as_deref();
        error.filter(|e| !e.is_empty() && !self.scanning())
    }

    pub fn last_scan(&self) -> String {
        let times = self.sources.iter().map(|s| s.last_scanned_at.as_deref());
        match times.flatten().max() {
            Some(time) => format!("Last scanned {}", fmt::ago(time)),
            None => "Not scanned yet".into(),
        }
    }

    pub fn sessions(&self) -> i64 {
        self.sources.iter().map(|s| s.sessions).sum()
    }

    /// A scan read sessions of this WSL system.
    pub fn has_read(&self, distro: &Distro) -> bool {
        let folder = format!("/{}/", distro.name);
        self.sources
            .iter()
            .flat_map(|s| s.root_path.lines())
            .any(|path| path.replace('\\', "/").contains(&folder))
    }

    /// WSL systems that do not run and that no scan read yet.
    pub fn unread_wsl(&self) -> impl Iterator<Item = &Distro> {
        self.wsl.iter().filter(|d| !d.running && !self.has_read(d))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn one_status_serves_every_screen() {
        let status: Status = serde_json::from_value(json!({
            "version": "1.2.3",
            "db_path": "/data/palinex.db",
            "fireworks_configured": true,
            "openrouter_configured": true,
            "total_sessions": 5,
            "background_scan": {
                "scanning": true, "first_scan": true, "last_error": null, "other": 1
            },
            "sources": [
                { "name": "codex_cli", "display_name": "Codex", "root_path": "/logs",
                  "detected": true, "enabled": true, "sessions": 5, "last_scanned_at": null },
                { "name": "pi", "sessions": 2 }
            ],
            "wsl": [{ "name": "Ubuntu", "running": true }],
            "agent_commands": [{ "agent": "Codex", "command": "x", "source": "codex_cli" }]
        }))
        .unwrap();
        assert_eq!(
            ["codex_cli", "pi", "new"].map(|s| status.label(s)),
            ["Codex", "pi", "new"]
        );
        assert!(status.openrouter_configured && status.first_scan_running());
        assert_eq!((status.sessions(), status.scan_error()), (7, None));
        assert_eq!(status.last_scan(), "Not scanned yet");
        assert_eq!((status.wsl.len(), status.agent_commands.len()), (1, 1));

        let failed: Status = serde_json::from_value(json!({
            "background_scan": { "scanning": false, "last_error": "no disk" }
        }))
        .unwrap();
        assert_eq!(failed.scan_error(), Some("no disk"));
        assert_eq!(
            serde_json::from_value::<Status>(json!({})).unwrap(),
            Status::default(),
            "an older engine can leave fields out"
        );
    }

    #[test]
    fn a_project_can_lack_a_folder_and_a_language() {
        let list: Vec<Project> = serde_json::from_value(json!([
            { "id": 3, "name": "shop", "root_path": "/code/shop", "sessions": 4,
              "total_tokens": 1200, "estimated_cost_usd": 0.5, "corrections": 1,
              "last_active": "2026-01-02T03:04:05Z", "primary_language": "Rust" },
            { "id": 4, "name": "notes", "root_path": null, "primary_language": null,
              "last_active": null }
        ]))
        .unwrap();
        assert_eq!((list[0].total_tokens, list[0].sessions), (1200.0, 4));
        assert_eq!(list[0].primary_language.as_deref(), Some("Rust"));
        assert_eq!((&list[1].root_path, list[1].sessions), (&None, 0));
    }
}
