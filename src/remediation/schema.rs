use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write as _;

// ---------------------------------------------------------------------------
// Normalized recommendation vocabulary
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecommendationCategory {
    OutputBudget,
    RecurringSetupFailure,
    RepeatedContextRead,
    VerificationFriction,
}

impl RecommendationCategory {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::OutputBudget => "output_budget",
            Self::RecurringSetupFailure => "recurring_setup_failure",
            Self::RepeatedContextRead => "repeated_context_read",
            Self::VerificationFriction => "verification_friction",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "output_budget" => Some(Self::OutputBudget),
            "recurring_setup_failure" => Some(Self::RecurringSetupFailure),
            "repeated_context_read" => Some(Self::RepeatedContextRead),
            "verification_friction" => Some(Self::VerificationFriction),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
    Low,
    Experimental,
}

impl Confidence {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
            Self::Experimental => "experimental",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "high" => Some(Self::High),
            "medium" => Some(Self::Medium),
            "low" => Some(Self::Low),
            "experimental" => Some(Self::Experimental),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecommendationState {
    Observed,
    Actionable,
    Experimental,
    Accepted,
    Dismissed,
    Resolved,
    Regressed,
}

impl RecommendationState {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Observed => "observed",
            Self::Actionable => "actionable",
            Self::Experimental => "experimental",
            Self::Accepted => "accepted",
            Self::Dismissed => "dismissed",
            Self::Resolved => "resolved",
            Self::Regressed => "regressed",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "observed" => Some(Self::Observed),
            "actionable" => Some(Self::Actionable),
            "experimental" => Some(Self::Experimental),
            "accepted" => Some(Self::Accepted),
            "dismissed" => Some(Self::Dismissed),
            "resolved" => Some(Self::Resolved),
            "regressed" => Some(Self::Regressed),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowupStatus {
    Improved,
    Unchanged,
    Regressed,
    InsufficientEvidence,
}

impl FollowupStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Improved => "improved",
            Self::Unchanged => "unchanged",
            Self::Regressed => "regressed",
            Self::InsufficientEvidence => "insufficient_evidence",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "improved" => Some(Self::Improved),
            "unchanged" => Some(Self::Unchanged),
            "regressed" => Some(Self::Regressed),
            "insufficient_evidence" => Some(Self::InsufficientEvidence),
            _ => None,
        }
    }
}

// ---------------------------------------------------------------------------
// Reviewable configuration suggestions
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSuggestion {
    pub target_path: String,
    pub current_setting: Option<String>,
    pub proposed_setting: String,
    pub diff_preview: String,
    pub evidence_refs: Vec<String>,
    pub expected_tradeoff: String,
    pub verification_experiment: String,
    pub revert_instructions: String,
}

/// Palinex config source names from `config.example.toml` / `src/config.rs`.
pub const KNOWN_PALINEX_SOURCES: [&str; 11] = [
    "deepseek_dsh",
    "hermes",
    "cursor",
    "claude_code",
    "codex_cli",
    "opencode",
    "gemini_cli",
    "antigravity",
    "pi",
    "copilot_cli",
    "mistral_vibe",
];

/// Only Palinex-owned config keys are accepted. Third-party schemas are never
/// guessed and no config file is ever written by this module.
pub fn is_known_palinex_config_key(key: &str) -> bool {
    let key = key.trim();
    if matches!(
        key,
        "openrouter.api_key"
            | "openrouter.base_url"
            | "openrouter.trajectory_model"
            | "openrouter.chat_model"
    ) {
        return true;
    }
    let mut parts = key.split('.');
    let (Some("sources"), Some(source), Some(field), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    KNOWN_PALINEX_SOURCES.contains(&source) && matches!(field, "enabled" | "paths")
}

/// Build a structured, reviewable suggestion for a known Palinex config key.
/// Returns an error for unsupported keys so callers cannot guess third-party
/// schemas. This only renders a diff preview; it never touches the filesystem.
pub fn build_config_suggestion(
    target_path: &str,
    key: &str,
    current_setting: Option<&str>,
    proposed_setting: &str,
    evidence_refs: Vec<String>,
    expected_tradeoff: &str,
    verification_experiment: &str,
    revert_instructions: Option<&str>,
) -> Result<ConfigSuggestion> {
    let key = key.trim();
    if !is_known_palinex_config_key(key) {
        return Err(anyhow!(
            "unsupported config key '{key}': only known Palinex config keys can be suggested"
        ));
    }
    let target_path = target_path.trim();
    if target_path.is_empty() {
        return Err(anyhow!("config suggestion target_path must not be empty"));
    }
    let current_repr = match current_setting.map(str::trim).filter(|s| !s.is_empty()) {
        Some(value) => format!("{key} = {value}"),
        None => format!("# {key} is not set"),
    };
    let proposed_repr = format!("{key} = {}", proposed_setting.trim());
    let diff_preview =
        format!("--- {target_path}\n+++ {target_path}\n- {current_repr}\n+ {proposed_repr}");
    let revert = revert_instructions
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(
            || match current_setting.map(str::trim).filter(|s| !s.is_empty()) {
                Some(value) => format!("Restore `{key} = {value}` in `{target_path}`."),
                None => format!("Remove `{key}` from `{target_path}`."),
            },
        );
    Ok(ConfigSuggestion {
        target_path: target_path.to_string(),
        current_setting: current_setting.map(str::to_string),
        proposed_setting: proposed_setting.trim().to_string(),
        diff_preview,
        evidence_refs,
        expected_tradeoff: expected_tradeoff.trim().to_string(),
        verification_experiment: verification_experiment.trim().to_string(),
        revert_instructions: revert,
    })
}

// ---------------------------------------------------------------------------
// Persisted records
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Recommendation {
    pub recommendation_id: String,
    pub category: RecommendationCategory,
    pub project_id: Option<i64>,
    pub harness_scope: Option<String>,
    pub model_provider_scope: Option<String>,
    pub problem_description: String,
    pub evidence_refs: Vec<String>,
    pub eligible_population: i64,
    pub observation_period: Option<String>,
    pub observed_impact: String,
    pub proposed_intervention: String,
    pub config_suggestion: Option<ConfigSuggestion>,
    pub expected_tradeoffs: String,
    pub verification_method: String,
    pub confidence: Confidence,
    pub state: RecommendationState,
    pub baseline_metric: Option<Value>,
    pub followup_status: Option<FollowupStatus>,
    pub followup_summary: Option<String>,
    pub recurrence_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemediationReport {
    pub generated_at: String,
    pub project_id: Option<i64>,
    pub recommendations: Vec<Recommendation>,
    pub summary: String,
}

impl RemediationReport {
    pub fn counts_by_state(&self) -> BTreeMap<String, usize> {
        let mut counts = BTreeMap::new();
        for rec in &self.recommendations {
            *counts.entry(rec.state.as_str().to_string()).or_insert(0) += 1;
        }
        counts
    }

    pub fn format_cli_report(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "Palinex remediation recommendations");
        let _ = writeln!(out, "Generated: {}", self.generated_at);
        if let Some(pid) = self.project_id {
            let _ = writeln!(out, "Project: #{}", pid);
        }
        let _ = writeln!(out, "Summary: {}", self.summary);
        if self.recommendations.is_empty() {
            let _ = writeln!(out, "No evidence-backed recommendations detected.");
        }
        for (idx, rec) in self.recommendations.iter().enumerate() {
            let _ = writeln!(
                out,
                "\n[{}] {} ({}, {})",
                idx + 1,
                rec.category.as_str(),
                rec.state.as_str(),
                rec.confidence.as_str()
            );
            let _ = writeln!(out, "Problem: {}", rec.problem_description);
            let _ = writeln!(out, "Observed impact: {}", rec.observed_impact);
            let _ = writeln!(out, "Proposed intervention: {}", rec.proposed_intervention);
            let _ = writeln!(out, "Expected tradeoffs: {}", rec.expected_tradeoffs);
            let _ = writeln!(out, "Verification: {}", rec.verification_method);
            if let Some(suggestion) = &rec.config_suggestion {
                let _ = writeln!(
                    out,
                    "Config suggestion ({}):\n{}",
                    suggestion.target_path, suggestion.diff_preview
                );
                let _ = writeln!(out, "Revert: {}", suggestion.revert_instructions);
            }
            if !rec.evidence_refs.is_empty() {
                let _ = writeln!(out, "Evidence: {}", rec.evidence_refs.join(", "));
            }
            if let Some(status) = rec.followup_status {
                let _ = writeln!(out, "Follow-up: {}", status.as_str());
            }
        }
        out
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FollowupAssessment {
    pub recommendation_id: String,
    pub category: RecommendationCategory,
    pub status: FollowupStatus,
    pub summary: String,
    pub baseline_metric: Option<Value>,
    pub current_metric: Option<Value>,
    pub evidence_refs: Vec<String>,
    pub evaluated_at: String,
    pub recommendation: Recommendation,
}

// ---------------------------------------------------------------------------
// Internal detector output
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub(crate) struct Candidate {
    pub recommendation_id: String,
    pub category: RecommendationCategory,
    pub project_id: Option<i64>,
    pub harness_scope: Option<String>,
    pub model_provider_scope: Option<String>,
    pub problem_description: String,
    pub evidence_refs: Vec<String>,
    pub eligible_population: i64,
    pub observation_period: Option<String>,
    pub observed_impact: String,
    pub proposed_intervention: String,
    pub config_suggestion: Option<ConfigSuggestion>,
    pub expected_tradeoffs: String,
    pub verification_method: String,
    pub confidence: Confidence,
    pub state: RecommendationState,
    pub baseline_metric: Option<Value>,
    /// Newest timestamp of the evidence supporting this candidate. Used to
    /// decide whether a resolved recommendation has recurred.
    pub latest_observation_at: Option<String>,
}

/// Stable deterministic recommendation key derived from category + scope key.
pub(crate) fn stable_recommendation_id(
    category: RecommendationCategory,
    scope_key: &str,
) -> String {
    let canonical = format!("{}:{}", category.as_str(), scope_key);
    let hash = crate::tasks::sha256_hex(&canonical);
    format!("{}:{}", category.as_str(), &hash[..16.min(hash.len())])
}

pub(crate) fn push_unique(list: &mut Vec<String>, value: String) {
    if !value.is_empty() && !list.iter().any(|v| v == &value) {
        list.push(value);
    }
}
