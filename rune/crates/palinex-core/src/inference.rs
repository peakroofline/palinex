use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::Notify;

pub const DEFAULT_FIREWORKS_BASE_URL: &str = "https://api.fireworks.ai/inference/v1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferenceConfig {
    /// Model identifier. Never hardcoded; must be configured by env/config.
    pub model: Option<String>,
    pub concurrency: usize,
    pub timeout_secs: u64,
    pub max_retries: usize,
    pub retry_base_delay_ms: u64,
    pub max_tokens: u32,
    pub temperature: f32,
    pub budget_usd: Option<f64>,
    pub max_requests: Option<usize>,
    /// Optional configured pricing. When absent, estimated cost is reported as
    /// unavailable rather than inventing prices.
    pub input_usd_per_million: Option<f64>,
    pub output_usd_per_million: Option<f64>,
    pub allow_high_risk_submission: bool,
    pub max_evidence_tokens: usize,
}

impl Default for InferenceConfig {
    fn default() -> Self {
        Self {
            model: None,
            concurrency: 2,
            timeout_secs: 60,
            max_retries: 2,
            retry_base_delay_ms: 500,
            max_tokens: 1200,
            temperature: 0.1,
            budget_usd: None,
            max_requests: None,
            input_usd_per_million: None,
            output_usd_per_million: None,
            allow_high_risk_submission: false,
            max_evidence_tokens: 4_000,
        }
    }
}

fn env_parse<T: std::str::FromStr>(key: &str) -> Option<T> {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<T>().ok())
}

impl InferenceConfig {
    pub fn from_env() -> Self {
        let mut cfg = Self {
            model: std::env::var("FIREWORKS_MODEL")
                .ok()
                .or_else(|| std::env::var("PALINEX_FIREWORKS_MODEL").ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty()),
            ..Self::default()
        };
        if let Some(v) = env_parse::<usize>("PALINEX_FIREWORKS_CONCURRENCY") {
            cfg.concurrency = v.clamp(1, 16);
        }
        if let Some(v) = env_parse::<u64>("PALINEX_FIREWORKS_TIMEOUT_SECS") {
            cfg.timeout_secs = v.clamp(5, 600);
        }
        if let Some(v) = env_parse::<usize>("PALINEX_FIREWORKS_MAX_RETRIES") {
            cfg.max_retries = v.min(5);
        }
        if let Some(v) = env_parse::<u64>("PALINEX_FIREWORKS_RETRY_BASE_DELAY_MS") {
            cfg.retry_base_delay_ms = v.min(10_000);
        }
        if let Some(v) = env_parse::<u32>("PALINEX_FIREWORKS_MAX_TOKENS") {
            cfg.max_tokens = v.clamp(128, 8_192);
        }
        if let Some(v) = env_parse::<f32>("PALINEX_FIREWORKS_TEMPERATURE") {
            cfg.temperature = v.clamp(0.0, 1.0);
        }
        if let Some(v) = env_parse::<f64>("PALINEX_FIREWORKS_BUDGET_USD") {
            cfg.budget_usd = Some(v.max(0.0));
        }
        if let Some(v) = env_parse::<usize>("PALINEX_FIREWORKS_MAX_REQUESTS") {
            cfg.max_requests = Some(v);
        }
        if let Some(v) = env_parse::<f64>("PALINEX_FIREWORKS_INPUT_USD_PER_MILLION") {
            cfg.input_usd_per_million = Some(v.max(0.0));
        }
        if let Some(v) = env_parse::<f64>("PALINEX_FIREWORKS_OUTPUT_USD_PER_MILLION") {
            cfg.output_usd_per_million = Some(v.max(0.0));
        }
        if let Ok(v) = std::env::var("PALINEX_FIREWORKS_ALLOW_HIGH_RISK") {
            cfg.allow_high_risk_submission =
                matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes");
        }
        if let Some(v) = env_parse::<usize>("PALINEX_FIREWORKS_MAX_EVIDENCE_TOKENS") {
            cfg.max_evidence_tokens = v.clamp(500, 32_000);
        }
        cfg
    }

    pub fn model_or_err(&self) -> Result<&str> {
        self.model
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("Fireworks model is not configured (set FIREWORKS_MODEL or PALINEX_FIREWORKS_MODEL)"))
    }

    pub fn pricing_configured(&self) -> bool {
        self.input_usd_per_million.is_some() && self.output_usd_per_million.is_some()
    }

    pub fn estimate_cost_usd(&self, prompt_tokens: u64, completion_tokens: u64) -> Option<f64> {
        match (self.input_usd_per_million, self.output_usd_per_million) {
            (Some(input_rate), Some(output_rate)) => Some(
                (prompt_tokens as f64) * input_rate / 1_000_000.0
                    + (completion_tokens as f64) * output_rate / 1_000_000.0,
            ),
            _ => None,
        }
    }

    /// Configuration relevant to semantic output caching. Concurrency,
    /// timeouts, retries and budget do not change the analysis result.
    pub fn cache_config_json(&self) -> serde_json::Value {
        serde_json::json!({
            "model": self.model,
            "max_tokens": self.max_tokens,
            "temperature": self.temperature,
            "max_evidence_tokens": self.max_evidence_tokens,
        })
    }
}

#[derive(Clone)]
pub struct FireworksClient {
    pub api_key: Option<String>,
    pub base_url: String,
    pub config: InferenceConfig,
    http: reqwest::Client,
}

#[derive(Debug, Serialize)]
struct ChatRequest {
    model: String,
    messages: Vec<ChatMessage>,
    temperature: f32,
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TokenUsage {
    pub prompt_tokens: u64,
    pub completion_tokens: u64,
    pub total_tokens: u64,
    pub estimated: bool,
}

#[derive(Debug, Clone)]
pub struct CompletionRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub schema_name: String,
    pub schema: serde_json::Value,
    pub max_tokens: u32,
    pub temperature: f32,
    #[allow(dead_code)] // carried for request correlation in callers/tests
    pub task_key: String,
    pub allowed_event_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionResponse {
    pub content: String,
    pub usage: TokenUsage,
    pub finish_reason: Option<String>,
    pub model: String,
    pub latency_ms: u64,
    /// What the provider charged, when it says so.
    pub cost_usd: Option<f64>,
}

/// The answer reached the token limit. It is useless, but it was paid for.
#[derive(Debug, Clone)]
pub struct TruncatedAnswer {
    pub model: String,
    pub prompt_tokens: i64,
    pub completion_tokens: i64,
    pub latency_ms: i64,
    pub cost_usd: Option<f64>,
}

impl TruncatedAnswer {
    pub fn new(payload: &serde_json::Value, requested: &str, started: Instant) -> Self {
        let count = |key: &str| payload["usage"][key].as_i64().unwrap_or(0);
        Self {
            model: payload["model"]
                .as_str()
                .filter(|m| !m.trim().is_empty())
                .unwrap_or(requested)
                .to_string(),
            prompt_tokens: count("prompt_tokens"),
            completion_tokens: count("completion_tokens"),
            latency_ms: started.elapsed().as_millis() as i64,
            cost_usd: payload["usage"]["cost"]
                .as_f64()
                .filter(|c| c.is_finite() && *c >= 0.0),
        }
    }
}

impl std::fmt::Display for TruncatedAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "provider response truncated (finish_reason=length)")
    }
}

impl std::error::Error for TruncatedAnswer {}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait SemanticBackend: Send + Sync {
    #[allow(dead_code)] // provider identification used for diagnostics and future logging
    fn backend_name(&self) -> &'static str;
    fn is_mock(&self) -> bool {
        false
    }
    fn complete<'a>(
        &'a self,
        request: CompletionRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<CompletionResponse>>;
}

#[derive(Clone, Default)]
pub struct CancellationToken {
    inner: Arc<CancelInner>,
}

#[derive(Default)]
struct CancelInner {
    cancelled: AtomicBool,
    notify: Notify,
}

impl CancellationToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::SeqCst);
        self.inner.notify.notify_waiters();
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    pub async fn cancelled(&self) {
        loop {
            let notified = self.inner.notify.notified();
            if self.is_cancelled() {
                return;
            }
            notified.await;
            if self.is_cancelled() {
                return;
            }
        }
    }
}

#[derive(Debug, Serialize)]
struct StructuredRequest<'a> {
    model: &'a str,
    messages: &'a [ChatMessage],
    temperature: f32,
    max_tokens: u32,
    response_format: ResponseFormat<'a>,
}

#[derive(Debug, Serialize)]
struct ResponseFormat<'a> {
    #[serde(rename = "type")]
    kind: &'static str,
    json_schema: JsonSchemaSpec<'a>,
}

#[derive(Debug, Serialize)]
struct JsonSchemaSpec<'a> {
    name: &'a str,
    schema: &'a serde_json::Value,
}

fn estimate_tokens_from_chars(chars: usize) -> u64 {
    chars.div_ceil(4) as u64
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
        Self::from_config(api_key, base_url, InferenceConfig::from_env())
    }

    pub fn from_config(api_key: Option<String>, base_url: String, config: InferenceConfig) -> Self {
        let timeout = Duration::from_secs(config.timeout_secs.clamp(5, 600));
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            api_key,
            base_url,
            config,
            http,
        }
    }

    #[allow(dead_code)] // builder-style override kept for callers that inject config
    pub fn with_config(mut self, config: InferenceConfig) -> Self {
        let timeout = Duration::from_secs(config.timeout_secs.clamp(5, 600));
        if let Ok(http) = reqwest::Client::builder().timeout(timeout).build() {
            self.http = http;
        }
        self.config = config;
        self
    }

    pub fn is_configured(&self) -> bool {
        self.api_key.is_some()
    }

    pub fn semantic_ready(&self) -> bool {
        self.api_key.is_some() && self.config.model_or_err().is_ok()
    }

    /// Models this key can use. Only the base models: the many routing and
    /// speed variants of each would bury them.
    pub async fn list_models(&self) -> Result<Vec<String>> {
        let key = self.api_key.as_deref().context("no API key")?;
        let url = format!("{}/models", self.base_url.trim_end_matches('/'));
        let request = self.http.get(url).bearer_auth(key);
        let response = request.timeout(Duration::from_secs(6)).send().await?;
        let list: serde_json::Value = response.error_for_status()?.json().await?;
        Ok(list["data"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|model| model["id"].as_str())
            .filter(|id| id.starts_with("accounts/fireworks/models/"))
            // These cannot answer a chat.
            .filter(|id| !id.contains("embedding") && !id.contains("reranker"))
            .map(str::to_string)
            .collect())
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
                temperature: self.config.temperature,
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

    async fn complete_structured(
        &self,
        request: CompletionRequest,
        cancel: &CancellationToken,
    ) -> Result<CompletionResponse> {
        let key = self
            .api_key
            .as_deref()
            .ok_or_else(|| anyhow!("FIREWORKS_API_KEY is not configured"))?;
        let model = if request.model.trim().is_empty() {
            self.config.model_or_err()?.to_string()
        } else {
            request.model.clone()
        };
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let body = StructuredRequest {
            model: &model,
            messages: &request.messages,
            temperature: request.temperature,
            max_tokens: request.max_tokens,
            response_format: ResponseFormat {
                kind: "json_schema",
                json_schema: JsonSchemaSpec {
                    name: &request.schema_name,
                    schema: &request.schema,
                },
            },
        };
        let prompt_chars: usize = request
            .messages
            .iter()
            .map(|m| m.content.chars().count())
            .sum();
        let started = Instant::now();
        let mut attempt = 0usize;
        let max_retries = self.config.max_retries;
        let base_delay = self.config.retry_base_delay_ms.max(1);

        loop {
            if cancel.is_cancelled() {
                return Err(anyhow!("inference cancelled"));
            }
            let send = self.http.post(&url).bearer_auth(key).json(&body).send();
            let timed = tokio::time::timeout(
                Duration::from_secs(self.config.timeout_secs.clamp(5, 600)),
                send,
            );
            let outcome = tokio::select! {
                _ = cancel.cancelled() => return Err(anyhow!("inference cancelled")),
                r = timed => r,
            };
            let mut retry_after_ms: Option<u64> = None;
            let last_error: String;
            match outcome {
                Err(_) => {
                    last_error = format!("request timed out after {}s", self.config.timeout_secs);
                }
                Ok(Err(e)) => {
                    let retryable = e.is_timeout() || e.is_connect();
                    last_error = format!(
                        "request failed: {}",
                        if retryable {
                            "timeout/connect"
                        } else {
                            "transport error"
                        }
                    );
                    if !retryable || attempt >= max_retries {
                        return Err(anyhow!("{last_error}"));
                    }
                }
                Ok(Ok(resp)) => {
                    let status = resp.status();
                    if status.is_success() {
                        let payload = tokio::select! {
                            _ = cancel.cancelled() => return Err(anyhow!("inference cancelled")),
                            r = resp.json::<serde_json::Value>() => r,
                        }
                        .map_err(|_| anyhow!("provider returned invalid JSON envelope"))?;
                        let content = payload
                            .pointer("/choices/0/message/content")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string();
                        let finish_reason = payload
                            .pointer("/choices/0/finish_reason")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string());
                        if finish_reason.as_deref() == Some("length") {
                            return Err(TruncatedAnswer::new(&payload, &model, started).into());
                        }
                        let usage_val = payload.get("usage");
                        let mut usage = TokenUsage {
                            prompt_tokens: usage_val
                                .and_then(|u| u.get("prompt_tokens"))
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0),
                            completion_tokens: usage_val
                                .and_then(|u| u.get("completion_tokens"))
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0),
                            total_tokens: usage_val
                                .and_then(|u| u.get("total_tokens"))
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0),
                            estimated: false,
                        };
                        if usage.prompt_tokens == 0 && usage.completion_tokens == 0 {
                            usage.prompt_tokens = estimate_tokens_from_chars(prompt_chars);
                            usage.completion_tokens =
                                estimate_tokens_from_chars(content.chars().count());
                            usage.total_tokens = usage.prompt_tokens + usage.completion_tokens;
                            usage.estimated = true;
                        } else if usage.total_tokens == 0 {
                            usage.total_tokens = usage.prompt_tokens + usage.completion_tokens;
                        }
                        return Ok(CompletionResponse {
                            content,
                            usage,
                            finish_reason,
                            // A router such as `auto` answers with its choice.
                            model: payload["model"]
                                .as_str()
                                .filter(|m| !m.trim().is_empty())
                                .map_or(model, str::to_string),
                            latency_ms: started.elapsed().as_millis() as u64,
                            cost_usd: usage_val
                                .and_then(|u| u.get("cost"))
                                .and_then(|v| v.as_f64())
                                .filter(|c| c.is_finite() && *c >= 0.0),
                        });
                    }
                    let retryable = status.as_u16() == 429 || status.is_server_error();
                    last_error = format!("provider returned HTTP {}", status.as_u16());
                    if !retryable || attempt >= max_retries {
                        return Err(anyhow!("{last_error}"));
                    }
                    if status.as_u16() == 429 {
                        if let Some(ra) = resp
                            .headers()
                            .get("retry-after")
                            .and_then(|v| v.to_str().ok())
                            .and_then(|s| s.trim().parse::<u64>().ok())
                        {
                            retry_after_ms = Some(ra.saturating_mul(1000).min(30_000));
                        }
                    }
                }
            }
            attempt += 1;
            let exp = base_delay.saturating_mul(1u64 << attempt.min(4));
            let delay = Duration::from_millis(retry_after_ms.unwrap_or(exp).min(30_000));
            tokio::select! {
                _ = cancel.cancelled() => return Err(anyhow!("inference cancelled")),
                _ = tokio::time::sleep(delay) => {}
            }
            if attempt > max_retries {
                return Err(anyhow!("{last_error}"));
            }
        }
    }
}

impl FireworksClient {
    /// Ask for plain text and read it as it is written. A model that thinks
    /// for minutes sends nothing in between, and without a stream such a
    /// connection is dropped.
    pub async fn complete_stream(
        &self,
        request: &CompletionRequest,
        cancel: &CancellationToken,
    ) -> Result<CompletionResponse> {
        let mut attempt = 0usize;
        loop {
            let sent = Instant::now();
            let result = tokio::select! {
                _ = cancel.cancelled() => return Err(anyhow!("inference cancelled")),
                r = self.read_stream(request, sent) => r,
            };
            let again = |e: &anyhow::Error| e.is::<RetryableError>();
            if attempt >= self.config.max_retries || !result.as_ref().is_err_and(again) {
                return result;
            }
            attempt += 1;
            let delay = self.config.retry_base_delay_ms.max(1) << attempt.min(4);
            tokio::select! {
                _ = cancel.cancelled() => return Err(anyhow!("inference cancelled")),
                _ = tokio::time::sleep(Duration::from_millis(delay.min(30_000))) => {}
            }
        }
    }

    async fn read_stream(
        &self,
        request: &CompletionRequest,
        started: Instant,
    ) -> Result<CompletionResponse> {
        let key = self.api_key.as_deref().context("no Fireworks API key")?;
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let body = serde_json::json!({
            "model": request.model,
            "messages": request.messages,
            "temperature": request.temperature,
            "max_tokens": request.max_tokens,
            "stream": true,
            "stream_options": { "include_usage": true },
        });
        let lost = |_| RetryableError("the connection was lost".to_string());
        let sending = self.http.post(url).bearer_auth(key).json(&body).send();
        let mut response = sending.await.map_err(lost)?;
        let status = response.status();
        if !status.is_success() {
            let message = format!("provider returned HTTP {}", status.as_u16());
            if status.as_u16() == 429 || status.is_server_error() {
                return Err(RetryableError(message).into());
            }
            return Err(anyhow!(message));
        }
        // One object in the shape of a normal answer, filled in by each event.
        let mut whole = serde_json::json!({ "model": request.model });
        let mut content = String::new();
        let mut finish_reason = None;
        let mut buffer: Vec<u8> = Vec::new();
        while let Some(bytes) = response.chunk().await.map_err(lost)? {
            buffer.extend_from_slice(&bytes);
            while let Some(end) = buffer.iter().position(|b| *b == b'\n') {
                let line: Vec<u8> = buffer.drain(..=end).collect();
                let line = String::from_utf8_lossy(&line);
                let Some(data) = line.trim().strip_prefix("data:") else {
                    continue;
                };
                let Ok(event) = serde_json::from_str::<serde_json::Value>(data.trim()) else {
                    continue;
                };
                if let Some(text) = event["choices"][0]["delta"]["content"].as_str() {
                    content.push_str(text);
                }
                if let Some(reason) = event["choices"][0]["finish_reason"].as_str() {
                    finish_reason = Some(reason.to_string());
                }
                for field in ["model", "usage"] {
                    if !event[field].is_null() {
                        whole[field] = event[field].clone();
                    }
                }
            }
        }
        // The numbers of a cut-off answer are read the same way.
        let seen = TruncatedAnswer::new(&whole, &request.model, started);
        match finish_reason.as_deref() {
            Some("length") => return Err(seen.into()),
            None => return Err(RetryableError("the answer stopped halfway".to_string()).into()),
            _ => {}
        }
        Ok(CompletionResponse {
            usage: TokenUsage {
                prompt_tokens: seen.prompt_tokens as u64,
                completion_tokens: seen.completion_tokens as u64,
                total_tokens: (seen.prompt_tokens + seen.completion_tokens) as u64,
                estimated: false,
            },
            content,
            finish_reason,
            model: seen.model,
            latency_ms: seen.latency_ms as u64,
            cost_usd: seen.cost_usd,
        })
    }
}

/// Worth another try: a lost connection, a full queue or a server error.
#[derive(Debug)]
struct RetryableError(String);

impl std::fmt::Display for RetryableError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RetryableError {}

impl SemanticBackend for FireworksClient {
    fn backend_name(&self) -> &'static str {
        "fireworks"
    }

    fn complete<'a>(
        &'a self,
        request: CompletionRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<CompletionResponse>> {
        Box::pin(async move { self.complete_structured(request, cancel).await })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cost_estimation_requires_configured_pricing() {
        let mut cfg = InferenceConfig::default();
        assert!(!cfg.pricing_configured());
        assert_eq!(cfg.estimate_cost_usd(1000, 500), None);
        cfg.input_usd_per_million = Some(0.5);
        cfg.output_usd_per_million = Some(2.0);
        assert!(cfg.pricing_configured());
        let cost = cfg.estimate_cost_usd(1_000_000, 500_000).unwrap();
        assert!((cost - 1.5).abs() < 1e-9);
    }

    #[tokio::test]
    async fn cancellation_token_resolves() {
        let token = CancellationToken::new();
        let clone = token.clone();
        let handle = tokio::spawn(async move {
            clone.cancelled().await;
            true
        });
        token.cancel();
        assert!(token.is_cancelled());
        let result = tokio::time::timeout(Duration::from_secs(1), handle)
            .await
            .unwrap()
            .unwrap();
        assert!(result);
    }

    #[test]
    fn model_must_be_configured() {
        let cfg = InferenceConfig::default();
        assert!(cfg.model_or_err().is_err());
    }
}
