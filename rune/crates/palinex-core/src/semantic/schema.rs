//! Explicit semantic response schema and validation.
//!
//! The model may describe claims and cite input evidence IDs. It may never
//! assign an independently verified outcome.

use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

pub const SEMANTIC_SCHEMA_VERSION: &str = "1";
pub const SEMANTIC_PROMPT_VERSION: &str = "task_semantic_v1";
pub const SEMANTIC_SCHEMA_NAME: &str = "palinex_task_semantic";

pub const ALLOWED_CATEGORIES: &[&str] = &[
    "feature_dev",
    "bug_fix_debug",
    "ml_experimentation_data",
    "refactor",
    "testing",
    "documentation",
    "repo_understanding_research",
    "env_setup_config_deps",
    "architecture_planning",
    "migration",
    "deployment",
    "code_review",
    "planning",
    "data_analysis",
    "research",
    "other",
];

pub const ALLOWED_RESOLUTION_STATUSES: &[&str] = &[
    "inconclusive",
    "claimed_resolved",
    "claimed_unresolved",
    "partial",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvidenceClaim {
    pub text: String,
    pub evidence_event_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resolution {
    pub status: String,
    pub evidence_event_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentReadiness {
    pub candidate: bool,
    pub missing_evidence: Vec<String>,
    pub evidence_event_ids: Vec<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SemanticTaskResult {
    pub objective: String,
    pub objective_evidence_event_ids: Vec<i64>,
    pub category: String,
    pub requirements: Vec<EvidenceClaim>,
    pub technologies: Vec<EvidenceClaim>,
    pub interventions: Vec<EvidenceClaim>,
    pub failure_patterns: Vec<EvidenceClaim>,
    pub resolution: Resolution,
    pub knowledge_candidates: Vec<EvidenceClaim>,
    pub automation_candidates: Vec<EvidenceClaim>,
    pub environment_readiness: EnvironmentReadiness,
    pub confidence_rationale: String,
}

fn claim_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["text", "evidence_event_ids"],
        "properties": {
            "text": {"type": "string", "minLength": 1},
            "evidence_event_ids": {
                "type": "array",
                "items": {"type": "integer"},
                "minItems": 1
            }
        }
    })
}

/// JSON schema for Fireworks `response_format: {type: "json_schema"}`.
pub fn semantic_output_schema() -> serde_json::Value {
    serde_json::json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "objective",
            "objective_evidence_event_ids",
            "category",
            "requirements",
            "technologies",
            "interventions",
            "failure_patterns",
            "resolution",
            "knowledge_candidates",
            "automation_candidates",
            "environment_readiness",
            "confidence_rationale"
        ],
        "properties": {
            "objective": {"type": "string", "minLength": 1},
            "objective_evidence_event_ids": {
                "type": "array",
                "items": {"type": "integer"},
                "minItems": 1
            },
            "category": {"type": "string", "enum": ALLOWED_CATEGORIES},
            "requirements": {"type": "array", "items": claim_schema()},
            "technologies": {"type": "array", "items": claim_schema()},
            "interventions": {"type": "array", "items": claim_schema()},
            "failure_patterns": {"type": "array", "items": claim_schema()},
            "resolution": {
                "type": "object",
                "additionalProperties": false,
                "required": ["status", "evidence_event_ids"],
                "properties": {
                    "status": {"type": "string", "enum": ALLOWED_RESOLUTION_STATUSES},
                    "evidence_event_ids": {
                        "type": "array",
                        "items": {"type": "integer"}
                    }
                }
            },
            "knowledge_candidates": {"type": "array", "items": claim_schema()},
            "automation_candidates": {"type": "array", "items": claim_schema()},
            "environment_readiness": {
                "type": "object",
                "additionalProperties": false,
                "required": ["candidate", "missing_evidence", "evidence_event_ids"],
                "properties": {
                    "candidate": {"type": "boolean"},
                    "missing_evidence": {
                        "type": "array",
                        "items": {"type": "string"}
                    },
                    "evidence_event_ids": {
                        "type": "array",
                        "items": {"type": "integer"}
                    }
                }
            },
            "confidence_rationale": {"type": "string", "minLength": 1}
        }
    })
}

fn validate_event_ids(
    field: &str,
    ids: &[i64],
    allowed: &HashSet<i64>,
    require_non_empty: bool,
) -> Result<()> {
    if require_non_empty && ids.is_empty() {
        return Err(anyhow!(
            "{field} must reference at least one input evidence event"
        ));
    }
    for id in ids {
        if *id <= 0 || !allowed.contains(id) {
            return Err(anyhow!(
                "invalid evidence reference in {field}: event_id {id} is not present in input evidence"
            ));
        }
    }
    Ok(())
}

fn validate_claims(field: &str, claims: &[EvidenceClaim], allowed: &HashSet<i64>) -> Result<()> {
    for (idx, claim) in claims.iter().enumerate() {
        if claim.text.trim().is_empty() {
            return Err(anyhow!("{field}[{idx}].text must not be empty"));
        }
        validate_event_ids(
            &format!("{field}[{idx}].evidence_event_ids"),
            &claim.evidence_event_ids,
            allowed,
            true,
        )?;
    }
    Ok(())
}

pub fn validate_semantic_result(
    result: &SemanticTaskResult,
    allowed_event_ids: &[i64],
) -> Result<()> {
    let allowed: HashSet<i64> = allowed_event_ids.iter().copied().collect();
    if result.objective.trim().is_empty() {
        return Err(anyhow!("objective must not be empty"));
    }
    validate_event_ids(
        "objective_evidence_event_ids",
        &result.objective_evidence_event_ids,
        &allowed,
        true,
    )?;
    if !ALLOWED_CATEGORIES.contains(&result.category.as_str()) {
        return Err(anyhow!(
            "category '{}' is not one of the allowed categories",
            result.category
        ));
    }
    validate_claims("requirements", &result.requirements, &allowed)?;
    validate_claims("technologies", &result.technologies, &allowed)?;
    validate_claims("interventions", &result.interventions, &allowed)?;
    validate_claims("failure_patterns", &result.failure_patterns, &allowed)?;
    validate_claims(
        "knowledge_candidates",
        &result.knowledge_candidates,
        &allowed,
    )?;
    validate_claims(
        "automation_candidates",
        &result.automation_candidates,
        &allowed,
    )?;

    if !ALLOWED_RESOLUTION_STATUSES.contains(&result.resolution.status.as_str()) {
        if matches!(
            result.resolution.status.as_str(),
            "verified" | "success" | "passed" | "verified_pass" | "resolved_verified"
        ) {
            return Err(anyhow!(
                "resolution.status '{}' is forbidden: model output cannot assign verified success",
                result.resolution.status
            ));
        }
        return Err(anyhow!(
            "resolution.status '{}' is not allowed",
            result.resolution.status
        ));
    }
    validate_event_ids(
        "resolution.evidence_event_ids",
        &result.resolution.evidence_event_ids,
        &allowed,
        result.resolution.status != "inconclusive",
    )?;

    validate_event_ids(
        "environment_readiness.evidence_event_ids",
        &result.environment_readiness.evidence_event_ids,
        &allowed,
        result.environment_readiness.candidate,
    )?;
    if result.confidence_rationale.trim().is_empty() {
        return Err(anyhow!("confidence_rationale must not be empty"));
    }
    Ok(())
}

pub fn parse_and_validate_semantic_result(
    content: &str,
    allowed_event_ids: &[i64],
) -> Result<SemanticTaskResult> {
    let trimmed = content.trim();
    let json_text = if trimmed.starts_with("```") {
        let without_start = trimmed
            .strip_prefix("```json")
            .or_else(|| trimmed.strip_prefix("```"))
            .unwrap_or(trimmed);
        without_start
            .strip_suffix("```")
            .unwrap_or(without_start)
            .trim()
    } else {
        trimmed
    };
    let value: serde_json::Value =
        serde_json::from_str(json_text).map_err(|_| anyhow!("model response is not valid JSON"))?;
    let result: SemanticTaskResult = serde_json::from_value(value)
        .map_err(|e| anyhow!("model response does not match schema: {e}"))?;
    validate_semantic_result(&result, allowed_event_ids)?;
    Ok(result)
}

/// Independently verified status is reserved for a separate execution or
/// explicit evidence-validation system. Semantic output is always unverified.
#[allow(dead_code)] // explicit policy helper kept for future verification flows
pub fn verification_status_for_semantic_output(_result: &SemanticTaskResult) -> &'static str {
    "unverified"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> SemanticTaskResult {
        SemanticTaskResult {
            objective: "Fix failing tests".to_string(),
            objective_evidence_event_ids: vec![1],
            category: "bug_fix_debug".to_string(),
            requirements: vec![EvidenceClaim {
                text: "Make tests pass".to_string(),
                evidence_event_ids: vec![1],
            }],
            technologies: vec![EvidenceClaim {
                text: "Python".to_string(),
                evidence_event_ids: vec![1],
            }],
            interventions: vec![],
            failure_patterns: vec![],
            resolution: Resolution {
                status: "inconclusive".to_string(),
                evidence_event_ids: vec![2],
            },
            knowledge_candidates: vec![],
            automation_candidates: vec![],
            environment_readiness: EnvironmentReadiness {
                candidate: false,
                missing_evidence: vec!["no_test_evidence".to_string()],
                evidence_event_ids: vec![],
            },
            confidence_rationale: "Synthetic validation fixture".to_string(),
        }
    }

    #[test]
    fn schema_requires_evidence_refs_and_forbids_verified_status() {
        let schema = semantic_output_schema();
        assert_eq!(schema["type"], "object");
        let allowed = vec![1, 2];
        assert!(validate_semantic_result(&valid(), &allowed).is_ok());

        let mut bad_ref = valid();
        bad_ref.objective_evidence_event_ids = vec![999];
        let err = validate_semantic_result(&bad_ref, &allowed)
            .unwrap_err()
            .to_string();
        assert!(err.contains("invalid evidence reference"));

        let mut verified = valid();
        verified.resolution.status = "verified".to_string();
        let err = validate_semantic_result(&verified, &allowed)
            .unwrap_err()
            .to_string();
        assert!(err.contains("forbidden"));

        let mut no_evidence = valid();
        no_evidence.requirements[0].evidence_event_ids.clear();
        assert!(validate_semantic_result(&no_evidence, &allowed).is_err());

        let mut bad_category = valid();
        bad_category.category = "made_up".to_string();
        assert!(validate_semantic_result(&bad_category, &allowed).is_err());
    }

    #[test]
    fn parse_rejects_invalid_json_and_unknown_fields() {
        assert!(parse_and_validate_semantic_result("not json", &[1]).is_err());
        let mut value = serde_json::to_value(valid()).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .insert("extra".to_string(), serde_json::json!(true));
        assert!(parse_and_validate_semantic_result(&value.to_string(), &[1, 2]).is_err());
        assert!(parse_and_validate_semantic_result(
            &serde_json::to_string(&valid()).unwrap(),
            &[1, 2]
        )
        .is_ok());
    }
}
