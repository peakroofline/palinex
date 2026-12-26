use crate::inference::InferenceConfig;
use crate::redaction::{RedactionPolicy, REDACTION_VERSION};
use crate::tasks::{sha256_hex, EvidenceBudget, EVIDENCE_SELECTION_VERSION};
use serde::{Deserialize, Serialize};

use super::schema::{SEMANTIC_PROMPT_VERSION, SEMANTIC_SCHEMA_VERSION};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticConfig {
    pub inference: InferenceConfig,
    pub prompt_version: String,
    pub schema_version: String,
    pub redaction_version: String,
    pub evidence_budget: EvidenceBudget,
    /// Output tokens assumed for preview cost estimates when pricing is
    /// configured. Actual jobs use configured max_tokens as an upper bound.
    pub preview_output_tokens: u64,
}

impl Default for SemanticConfig {
    fn default() -> Self {
        let inference = InferenceConfig::default();
        let evidence_budget = EvidenceBudget::from_token_budget(inference.max_evidence_tokens);
        Self {
            inference,
            prompt_version: SEMANTIC_PROMPT_VERSION.to_string(),
            schema_version: SEMANTIC_SCHEMA_VERSION.to_string(),
            redaction_version: REDACTION_VERSION.to_string(),
            evidence_budget,
            preview_output_tokens: 600,
        }
    }
}

impl SemanticConfig {
    pub fn from_env() -> Self {
        let inference = InferenceConfig::from_env();
        let evidence_budget = EvidenceBudget::from_token_budget(inference.max_evidence_tokens);
        Self {
            inference,
            prompt_version: SEMANTIC_PROMPT_VERSION.to_string(),
            schema_version: SEMANTIC_SCHEMA_VERSION.to_string(),
            redaction_version: REDACTION_VERSION.to_string(),
            evidence_budget,
            preview_output_tokens: 600,
        }
    }

    pub fn pricing_configured(&self) -> bool {
        self.inference.pricing_configured()
    }

    pub fn model_display(&self) -> String {
        self.inference
            .model
            .clone()
            .unwrap_or_else(|| "unconfigured".to_string())
    }

    pub fn model_for_request(&self, is_mock: bool) -> anyhow::Result<String> {
        if is_mock {
            Ok(self
                .inference
                .model
                .clone()
                .unwrap_or_else(|| "mock-semantic-v1".to_string()))
        } else {
            self.inference.model_or_err().map(|s| s.to_string())
        }
    }

    pub fn estimate_cost_usd(&self, prompt_tokens: u64, completion_tokens: u64) -> Option<f64> {
        self.inference
            .estimate_cost_usd(prompt_tokens, completion_tokens)
    }

    pub fn cache_config_json(&self) -> serde_json::Value {
        serde_json::json!({
            "prompt_version": self.prompt_version,
            "schema_version": self.schema_version,
            "redaction_version": self.redaction_version,
            "evidence_selection_version": EVIDENCE_SELECTION_VERSION,
            "inference": self.inference.cache_config_json(),
            "evidence_budget": self.evidence_budget,
        })
    }

    pub fn config_hash(&self) -> String {
        sha256_hex(&serde_json::to_string(&self.cache_config_json()).unwrap_or_default())
    }

    pub fn redaction_policy(&self, sensitive_terms: Vec<String>) -> RedactionPolicy {
        RedactionPolicy {
            sensitive_terms,
            redact_all_urls: true,
            allow_high_risk_submission: self.inference.allow_high_risk_submission,
        }
    }

    pub fn budget_usd(&self) -> Option<f64> {
        self.inference.budget_usd
    }
}
