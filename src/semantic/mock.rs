use anyhow::{anyhow, Result};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use crate::inference::{
    BoxFuture, CancellationToken, ChatMessage, CompletionRequest, CompletionResponse,
    SemanticBackend, TokenUsage,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // failure-injection variants are exercised by unit tests and the demo path
pub enum MockBehavior {
    Valid,
    InvalidJson,
    HallucinatedRef,
    VerifiedClaim,
    InvalidSchema,
    MissingObjective,
}

pub struct MockBackend {
    behavior: MockBehavior,
    delay_ms: u64,
    fail_first_n: AtomicUsize,
    calls: AtomicUsize,
    requests: Mutex<Vec<CompletionRequest>>,
}

#[allow(dead_code)] // test-support helpers for the mock semantic backend
impl MockBackend {
    pub fn new(behavior: MockBehavior) -> Self {
        Self {
            behavior,
            delay_ms: 0,
            fail_first_n: AtomicUsize::new(0),
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        }
    }

    pub fn with_delay(mut self, delay_ms: u64) -> Self {
        self.delay_ms = delay_ms;
        self
    }

    pub fn with_fail_first(mut self, n: usize) -> Self {
        self.fail_first_n = AtomicUsize::new(n);
        self
    }

    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    pub fn last_request(&self) -> Option<CompletionRequest> {
        self.requests.lock().unwrap().last().cloned()
    }

    pub fn last_messages(&self) -> Option<Vec<ChatMessage>> {
        self.last_request().map(|r| r.messages)
    }

    fn valid_json(request: &CompletionRequest) -> serde_json::Value {
        let ids = &request.allowed_event_ids;
        let first = ids.first().copied().unwrap_or(1);
        let last = ids.last().copied().unwrap_or(first);
        json!({
            "objective": "Synthetic objective derived from evidence",
            "objective_evidence_event_ids": [first],
            "category": "feature_dev",
            "requirements": [
                {"text": "Synthetic requirement observed in evidence", "evidence_event_ids": [first]}
            ],
            "technologies": [
                {"text": "Python", "evidence_event_ids": [first]}
            ],
            "interventions": [],
            "failure_patterns": [],
            "resolution": {
                "status": "inconclusive",
                "evidence_event_ids": [last]
            },
            "knowledge_candidates": [
                {"text": "Synthetic reusable knowledge candidate", "evidence_event_ids": [first]}
            ],
            "automation_candidates": [
                {"text": "Synthetic automation candidate", "evidence_event_ids": [first]}
            ],
            "environment_readiness": {
                "candidate": false,
                "missing_evidence": ["mock fixture does not include workspace state"],
                "evidence_event_ids": [first]
            },
            "confidence_rationale": "Mock backend response for synthetic tests only"
        })
    }
}

impl SemanticBackend for MockBackend {
    fn backend_name(&self) -> &'static str {
        "mock"
    }

    fn is_mock(&self) -> bool {
        true
    }

    fn complete<'a>(
        &'a self,
        request: CompletionRequest,
        cancel: &'a CancellationToken,
    ) -> BoxFuture<'a, Result<CompletionResponse>> {
        Box::pin(async move {
            let started = Instant::now();
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.requests.lock().unwrap().push(request.clone());
            if self.delay_ms > 0 {
                tokio::select! {
                    _ = cancel.cancelled() => return Err(anyhow!("inference cancelled")),
                    _ = tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)) => {}
                }
            }
            if cancel.is_cancelled() {
                return Err(anyhow!("inference cancelled"));
            }
            let prev = self.fail_first_n.load(Ordering::SeqCst);
            if prev > 0 {
                self.fail_first_n.store(prev - 1, Ordering::SeqCst);
                return Err(anyhow!("mock transient failure"));
            }
            if request.allowed_event_ids.is_empty() {
                return Err(anyhow!("mock backend received no allowed event ids"));
            }
            let content = match self.behavior {
                MockBehavior::Valid => serde_json::to_string(&Self::valid_json(&request))?,
                MockBehavior::InvalidJson => "not valid json".to_string(),
                MockBehavior::HallucinatedRef => {
                    let mut v = Self::valid_json(&request);
                    v["objective_evidence_event_ids"] = json!([999_999_999]);
                    serde_json::to_string(&v)?
                }
                MockBehavior::VerifiedClaim => {
                    let mut v = Self::valid_json(&request);
                    v["resolution"]["status"] = json!("verified");
                    serde_json::to_string(&v)?
                }
                MockBehavior::InvalidSchema => json!({"objective": 123}).to_string(),
                MockBehavior::MissingObjective => {
                    let mut v = Self::valid_json(&request);
                    v["objective"] = json!("");
                    serde_json::to_string(&v)?
                }
            };
            let prompt_chars: usize = request
                .messages
                .iter()
                .map(|m| m.content.chars().count())
                .sum();
            let prompt_tokens = prompt_chars.div_ceil(4) as u64;
            let completion_tokens = content.chars().count().div_ceil(4) as u64;
            Ok(CompletionResponse {
                content,
                usage: TokenUsage {
                    prompt_tokens,
                    completion_tokens,
                    total_tokens: prompt_tokens + completion_tokens,
                    estimated: true,
                },
                finish_reason: Some("stop".to_string()),
                model: request.model,
                latency_ms: started.elapsed().as_millis() as u64,
                cost_usd: None,
            })
        })
    }
}
