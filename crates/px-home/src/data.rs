//! What Home reads from the API. Only the fields that it shows.

use serde::Deserialize;

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Overview {
    pub total_sessions: i64,
    pub total_projects: i64,
    pub total_models: i64,
    pub total_input_tokens: f64,
    pub total_output_tokens: f64,
    pub total_cache_read_tokens: f64,
    pub total_cache_write_tokens: f64,
    pub total_tool_calls: f64,
    pub total_corrections: f64,
    pub total_errors: f64,
    pub estimated_cost_usd: f64,
    pub sessions_without_model_usage: i64,
    pub sessions_zero_token: i64,
    pub token_telemetry_coverage: f64,
    pub token_pricing_coverage: f64,
    pub pricing_source: String,
    pub pricing_version: String,
    pub unknown_model_tokens: f64,
    pub daily_usage: Vec<UsageRow>,
    pub top_models: Vec<Model>,
    pub top_projects: Vec<Project>,
    pub top_tools: Vec<Tool>,
    pub range_from: Option<String>,
    pub range_to: Option<String>,
}

impl Overview {
    pub fn all_tokens(&self) -> f64 {
        self.total_input_tokens
            + self.total_output_tokens
            + self.total_cache_read_tokens
            + self.total_cache_write_tokens
    }
}

/// One day (or hour), agent and model.
#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct UsageRow {
    #[serde(alias = "hour")]
    pub day: String,
    pub source: String,
    pub model: String,
    pub tokens: f64,
    pub cache_tokens: f64,
    pub cost_usd: f64,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct Model {
    pub model: String,
    pub model_family: String,
    pub sessions: i64,
    pub turns: i64,
    pub input_tokens: f64,
    pub output_tokens: f64,
    pub cache_read_tokens: f64,
    pub cache_write_tokens: f64,
    pub estimated_cost_usd: f64,
    pub pricing_status: String,
}

impl Model {
    pub fn in_out(&self) -> f64 {
        self.input_tokens + self.output_tokens
    }
    pub fn cache(&self) -> f64 {
        self.cache_read_tokens + self.cache_write_tokens
    }
    pub fn all_tokens(&self) -> f64 {
        self.in_out() + self.cache()
    }
    pub fn unpriced(&self) -> bool {
        self.pricing_status == "includes_unknown_model"
    }
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub root_path: String,
    pub sessions: i64,
    pub total_tokens: f64,
    pub estimated_cost_usd: f64,
    pub last_active: Option<String>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct Tool {
    pub tool_name: String,
    pub calls: f64,
    pub errors: f64,
}

impl Tool {
    pub fn error_rate(&self) -> f64 {
        if self.calls > 0.0 {
            self.errors / self.calls * 100.0
        } else {
            0.0
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Hourly {
    pub rows: Vec<UsageRow>,
    pub shortened_to: Option<String>,
    pub untimed_tokens: f64,
    pub window_from: Option<String>,
    pub window_to: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Status {
    pub sources: Vec<Source>,
    pub background_scan: Option<Scan>,
    pub wsl: Vec<Distro>,
    pub agent_commands: Vec<AgentCommand>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Source {
    pub name: String,
    pub display_name: String,
    pub detected: bool,
    pub enabled: bool,
    pub sessions: i64,
    pub root_path: String,
    pub last_scanned_at: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Scan {
    pub scanning: bool,
    pub first_scan: bool,
    pub last_error: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Distro {
    pub name: String,
    pub running: bool,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct AgentCommand {
    pub agent: String,
    pub command: String,
    pub source: String,
}

impl Status {
    pub fn scanning(&self) -> bool {
        self.background_scan.as_ref().is_some_and(|s| s.scanning)
    }

    pub fn first_scan_running(&self) -> bool {
        self.background_scan
            .as_ref()
            .is_some_and(|s| s.scanning && s.first_scan)
    }

    /// Why the last scan failed, unless one runs now.
    pub fn scan_error(&self) -> Option<&str> {
        let scan = self.background_scan.as_ref().filter(|s| !s.scanning)?;
        scan.last_error.as_deref().filter(|e| !e.is_empty())
    }

    pub fn label<'a>(&'a self, source: &'a str) -> &'a str {
        match self.sources.iter().find(|s| s.name == source) {
            Some(s) if !s.display_name.is_empty() => &s.display_name,
            _ => source,
        }
    }

    /// WSL systems that do not run and that no scan read yet.
    pub fn unread_wsl(&self) -> impl Iterator<Item = &Distro> {
        self.wsl.iter().filter(|d| {
            !d.running
                && !self.sources.iter().any(|s| {
                    s.root_path
                        .lines()
                        .any(|folder| folder.replace('\\', "/").contains(&format!("/{}/", d.name)))
                })
        })
    }
}

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct Session {
    pub id: String,
    pub source_name: String,
    pub project_name: Option<String>,
    pub title: Option<String>,
    pub started_at: Option<String>,
    pub message_count: i64,
    pub tool_call_count: i64,
    pub input_tokens: f64,
    pub output_tokens: f64,
    pub estimated_cost_usd: f64,
    pub correction_signals: i64,
    pub error_signals: i64,
}

/// A title without the marks and entities that some agents write into it.
pub fn plain_title(text: &str) -> String {
    text.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
        .replace('`', "")
        .trim()
        .to_string()
}

/// Two letters for the square in front of a project.
pub fn monogram(name: &str) -> String {
    let mut words = name
        .split(|c: char| c.is_whitespace() || "_-./".contains(c))
        .filter(|w| !w.is_empty());
    match (words.next(), words.next()) {
        (None, _) => "PX".into(),
        (Some(one), None) => one.chars().take(2).collect::<String>().to_uppercase(),
        (Some(a), Some(b)) => a
            .chars()
            .take(1)
            .chain(b.chars().take(1))
            .collect::<String>()
            .to_uppercase(),
    }
}
