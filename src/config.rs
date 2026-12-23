use crate::inference::FireworksClient;
use anyhow::{anyhow, Context, Result};
use directories::{BaseDirs, ProjectDirs};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;

pub const DEFAULT_OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
pub const DEFAULT_OPENROUTER_TRAJECTORY_MODEL: &str = "langchain/raven-1:free";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct AppConfig {
    #[serde(default)]
    pub sources: BTreeMap<String, SourceConfig>,
    #[serde(default)]
    pub openrouter: OpenRouterConfig,
    #[serde(default)]
    pub fireworks: FireworksConfig,
    #[serde(default)]
    pub wsl: crate::wsl::WslConfig,
    #[serde(default)]
    pub prices: PriceConfig,
}

/// The daily download of the public model price list.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PriceConfig {
    #[serde(default = "default_true")]
    pub auto_update: bool,
}

impl Default for PriceConfig {
    fn default() -> Self {
        Self { auto_update: true }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OpenRouterConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trajectory_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_model: Option<String>,
}

/// A Fireworks key and model saved in Settings. They win over the
/// environment variables.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FireworksConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

impl FireworksConfig {
    fn saved(value: &Option<String>) -> Option<String> {
        value
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_string)
    }

    /// Where the key comes from: "config", "env" or "none".
    pub fn key_source(&self) -> &'static str {
        if Self::saved(&self.api_key).is_some() {
            "config"
        } else if self.client().is_configured() {
            "env"
        } else {
            "none"
        }
    }

    pub fn client(&self) -> FireworksClient {
        let mut client = FireworksClient::from_env();
        if let Some(key) = Self::saved(&self.api_key) {
            client.api_key = Some(key);
            // A key without a model would leave most features off.
            client
                .config
                .model
                .get_or_insert_with(|| "auto".to_string());
        }
        if let Some(model) = Self::saved(&self.model) {
            client.config.model = Some(model);
        }
        client
    }
}

impl OpenRouterConfig {
    /// Resolve the API key from config first, then the environment.
    /// Returns the key together with its source ("config", "env" or "none").
    pub fn effective_api_key(&self) -> (Option<String>, &'static str) {
        if let Some(key) = self
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty())
        {
            return (Some(key.to_string()), "config");
        }
        if let Ok(key) = std::env::var("OPENROUTER_API_KEY") {
            let trimmed = key.trim();
            if !trimmed.is_empty() {
                return (Some(trimmed.to_string()), "env");
            }
        }
        (None, "none")
    }

    pub fn effective_base_url(&self) -> String {
        if let Some(url) = self
            .base_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
        {
            return url.to_string();
        }
        if let Ok(url) = std::env::var("OPENROUTER_BASE_URL") {
            let trimmed = url.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        DEFAULT_OPENROUTER_BASE_URL.to_string()
    }

    pub fn effective_trajectory_model(&self) -> String {
        if let Some(model) = self
            .trajectory_model
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty())
        {
            return model.to_string();
        }
        if let Ok(model) = std::env::var("OPENROUTER_TRAJECTORY_MODEL") {
            let trimmed = model.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        DEFAULT_OPENROUTER_TRAJECTORY_MODEL.to_string()
    }

    /// Mask an API key so the middle characters never leak.
    /// Keys shorter than 14 characters are fully masked.
    pub fn mask_api_key(key: &str) -> String {
        let key = key.trim();
        let len = key.chars().count();
        if len < 14 {
            return "***".to_string();
        }
        let prefix: String = key.chars().take(9).collect();
        let suffix: String = key.chars().skip(len - 3).collect();
        format!("{prefix}...{suffix}")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub paths: Vec<String>,
}

fn default_true() -> bool {
    true
}

impl Default for SourceConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            paths: Vec::new(),
        }
    }
}

impl AppConfig {
    pub fn config_path() -> Option<PathBuf> {
        if let Ok(custom) = std::env::var("PALINEX_CONFIG_PATH") {
            if !custom.trim().is_empty() {
                return Some(PathBuf::from(custom));
            }
        }
        ProjectDirs::from("dev", "palinex", "palinex")
            .map(|dirs| dirs.config_dir().join("config.toml"))
    }

    pub fn load() -> Result<Self> {
        let Some(path) = Self::config_path() else {
            return Ok(Self::default());
        };
        if !path.exists() {
            return Ok(Self::default());
        }
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("failed to read config {}", path.display()))?;
        let cfg: Self = toml::from_str(&text)
            .with_context(|| format!("failed to parse config {}", path.display()))?;
        Ok(cfg)
    }

    /// Persist the configuration to `Self::config_path()` as TOML.
    pub fn save(&self) -> Result<PathBuf> {
        let path =
            Self::config_path().ok_or_else(|| anyhow!("could not resolve Palinex config path"))?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).with_context(|| {
                    format!("failed to create config directory {}", parent.display())
                })?;
            }
        }
        let text = toml::to_string_pretty(self).context("failed to serialize config to TOML")?;
        std::fs::write(&path, text)
            .with_context(|| format!("failed to write config {}", path.display()))?;
        Ok(path)
    }

    pub fn source(&self, name: &str) -> SourceConfig {
        self.sources.get(name).cloned().unwrap_or_default()
    }

    pub fn is_enabled(&self, name: &str) -> bool {
        self.source(name).enabled
    }

    pub fn expanded_paths(&self, name: &str) -> Vec<PathBuf> {
        self.source(name)
            .paths
            .iter()
            .map(|p| expand_tilde(p))
            .collect()
    }
}

pub fn expand_tilde(raw: &str) -> PathBuf {
    let trimmed = raw.trim();
    if trimmed == "~" {
        if let Some(home) = home_path() {
            return home;
        }
        return PathBuf::from(trimmed);
    }
    if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        if let Some(home) = home_path() {
            return home.join(rest);
        }
    }
    PathBuf::from(trimmed)
}

fn home_path() -> Option<PathBuf> {
    for key in ["HOME", "USERPROFILE"] {
        if let Ok(v) = std::env::var(key) {
            if !v.trim().is_empty() {
                return Some(PathBuf::from(v));
            }
        }
    }
    BaseDirs::new().map(|b| b.home_dir().to_path_buf())
}
