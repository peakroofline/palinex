use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};

pub const DEFAULT_FIREWORKS_BASE_URL: &str = "https://api.fireworks.ai/inference/v1";

#[derive(Clone)]
pub struct FireworksClient {
    pub api_key: Option<String>,
    pub base_url: String,
    http: reqwest::Client,
}

#[derive(Debug, Serialize)]
struct ChatRequest {
    model: String,
    messages: Vec<ChatMessage>,
    temperature: f32,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

impl FireworksClient {
    pub fn from_env() -> Self {
        let api_key = std::env::var("FIREWORKS_API_KEY")
            .ok()
            .filter(|s| !s.trim().is_empty());
        let base_url = std::env::var("FIREWORKS_BASE_URL")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| DEFAULT_FIREWORKS_BASE_URL.to_string());

        Self {
            api_key,
            base_url,
            http: reqwest::Client::new(),
        }
    }

    pub fn is_configured(&self) -> bool {
        self.api_key.is_some()
    }

    #[allow(dead_code)]
    pub async fn chat_completion(&self, model: &str, messages: Vec<ChatMessage>) -> Result<String> {
        let key = self
            .api_key
            .as_deref()
            .ok_or_else(|| anyhow!("FIREWORKS_API_KEY is not configured"))?;

        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let resp = self
            .http
            .post(url)
            .bearer_auth(key)
            .json(&ChatRequest {
                model: model.to_string(),
                messages,
                temperature: 0.2,
            })
            .send()
            .await?
            .error_for_status()?
            .json::<serde_json::Value>()
            .await?;

        let content = resp
            .pointer("/choices/0/message/content")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        Ok(content)
    }
}
