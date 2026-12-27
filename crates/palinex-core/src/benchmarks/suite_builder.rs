//! Personalized deterministic benchmark suite builder.
//!
//! Selects a template mix and difficulties from capability weights (or suite
//! type defaults), optionally asks Fireworks for per-slot difficulty/flavor
//! parameters, then deterministically generates every task, oracle, and mutant
//! check in Rust before persisting a validated `derived` benchmark.

use anyhow::{anyhow, Context, Result};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use crate::inference::{CancellationToken, ChatMessage, CompletionRequest, SemanticBackend};
use crate::tasks::sha256_hex;

use super::builder::{create_benchmark, get_benchmark_detail, insert_task};
use super::schema::{BenchmarkDetail, NewBenchmark, NewBenchmarkTask};
use super::templates::{
    derive_seed, instantiate_template_with_params, verify_template_instance, SeededRng,
    TemplateInstance, TemplateSpec, TemplateStressParams, TemplateVerificationReport, CAPABILITIES,
    TEMPLATE_SPECS,
};

pub const GENERATION_MANIFEST_MARKER: &str = "GENERATION_MANIFEST_JSON:";

pub const SUITE_TYPES: &[&str] = &[
    "daily_driver",
    "pain_points",
    "expensive_work",
    "context_efficiency",
];
pub const MIN_TASK_COUNT: usize = 4;
pub const MAX_TASK_COUNT: usize = 32;
pub const DEFAULT_TASK_COUNT: usize = 12;

pub const REQUIREMENT_FAMILY_DUPLICATE_DEDUP: &str = "duplicate_dedup";
pub const REQUIREMENT_FAMILY_MISSING_FIELD_SCHEMA: &str = "missing_field_schema";
pub const REQUIREMENT_FAMILY_TEMPORAL_BOUNDARY_WINDOW: &str = "temporal_boundary_window";
pub const REQUIREMENT_FAMILY_FALSY_FALLBACK_OVERRIDE: &str = "falsy_fallback_override";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ExtractedTaskRequirements {
    pub task_family: String,
    pub operations: Vec<String>,
    pub constraints: Vec<String>,
    pub edge_cases: Vec<String>,
    pub historical_friction: Vec<String>,
    pub evidence_refs: Vec<String>,
    pub matched_session_count: usize,
    pub prevalence_ratio: f64,
}

fn default_task_count() -> usize {
    DEFAULT_TASK_COUNT
}

fn default_suite_type() -> String {
    "daily_driver".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PersonalizedSuiteRequest {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default = "default_suite_type")]
    pub suite_type: String,
    #[serde(default = "default_task_count")]
    pub task_count: usize,
    #[serde(default)]
    pub seed: Option<u64>,
    #[serde(default)]
    pub capability_weights: Option<BTreeMap<String, f64>>,
    #[serde(default)]
    pub use_fireworks_params: bool,
    #[serde(default)]
    pub fingerprint_method: Option<String>,
    #[serde(default)]
    pub fingerprint_hash: Option<String>,
    #[serde(default)]
    pub period_from: Option<String>,
    #[serde(default)]
    pub period_to: Option<String>,
    #[serde(default)]
    pub stress_params: Option<TemplateStressParams>,
    #[serde(default)]
    pub evidence_summary: Option<Vec<String>>,
    #[serde(default)]
    pub project_id: Option<i64>,
    #[serde(default)]
    pub extracted_requirements: Option<Vec<ExtractedTaskRequirements>>,
}

impl Default for PersonalizedSuiteRequest {
    fn default() -> Self {
        Self {
            name: None,
            suite_type: default_suite_type(),
            task_count: DEFAULT_TASK_COUNT,
            seed: None,
            capability_weights: None,
            use_fireworks_params: false,
            fingerprint_method: None,
            fingerprint_hash: None,
            period_from: None,
            period_to: None,
            stress_params: None,
            evidence_summary: None,
            project_id: None,
            extracted_requirements: None,
        }
    }
}

fn normalize_fingerprint_method(raw: Option<&str>) -> String {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("semantic_refined") => "semantic_refined".to_string(),
        _ => "deterministic".to_string(),
    }
}

fn compute_fingerprint_hash(
    weights: &BTreeMap<String, f64>,
    suite_type: &str,
    period_from: Option<&str>,
    period_to: Option<&str>,
    method: &str,
) -> String {
    let weights_json = serde_json::to_string(weights).unwrap_or_else(|_| "{}".to_string());
    sha256_hex(&format!(
        "fingerprint_method={method}|suite_type={suite_type}|period_from={}|period_to={}|weights={weights_json}",
        period_from.unwrap_or(""),
        period_to.unwrap_or("")
    ))
}

fn stress_params_from_requirements(
    requirements: &[ExtractedTaskRequirements],
) -> TemplateStressParams {
    let mut stress = TemplateStressParams::default();
    let mut edge_cases: BTreeSet<String> = BTreeSet::new();
    for requirement in requirements {
        match requirement.task_family.as_str() {
            REQUIREMENT_FAMILY_DUPLICATE_DEDUP => stress.duplicate_boost = true,
            REQUIREMENT_FAMILY_MISSING_FIELD_SCHEMA => stress.missing_field_boost = true,
            REQUIREMENT_FAMILY_TEMPORAL_BOUNDARY_WINDOW => stress.boundary_boost = true,
            REQUIREMENT_FAMILY_FALSY_FALLBACK_OVERRIDE => stress.falsy_boost = true,
            _ => {}
        }
        edge_cases.extend(requirement.edge_cases.iter().cloned());
    }
    stress.edge_cases = edge_cases.into_iter().collect();
    stress
}

fn requirement_matches_template(
    requirement: &ExtractedTaskRequirements,
    template_id: &str,
) -> bool {
    match requirement.task_family.as_str() {
        REQUIREMENT_FAMILY_DUPLICATE_DEDUP => matches!(
            template_id,
            "csv_schema_normalize" | "nested_json_rollup" | "buggy_state_machine"
        ),
        REQUIREMENT_FAMILY_MISSING_FIELD_SCHEMA => matches!(
            template_id,
            "csv_schema_normalize"
                | "nested_json_rollup"
                | "rank_filter_tiebreak"
                | "buggy_config_fallback"
        ),
        REQUIREMENT_FAMILY_TEMPORAL_BOUNDARY_WINDOW => {
            matches!(template_id, "utc_range_window" | "nested_json_rollup")
        }
        REQUIREMENT_FAMILY_FALSY_FALLBACK_OVERRIDE => {
            matches!(
                template_id,
                "buggy_config_fallback" | "constraint_preserving_edit"
            )
        }
        _ => false,
    }
}

fn stress_reasons(stress: &TemplateStressParams) -> Vec<String> {
    let mut reasons = Vec::new();
    if stress.duplicate_boost {
        reasons.push("Duplicate-record stress boost active".to_string());
    }
    if stress.missing_field_boost {
        reasons.push("Missing-field stress boost active".to_string());
    }
    if stress.boundary_boost {
        reasons.push("Boundary-condition stress boost active".to_string());
    }
    if stress.falsy_boost {
        reasons.push("Falsy-value stress boost active".to_string());
    }
    reasons
}

fn relevant_evidence_for_task(
    evidence_summary: &[String],
    capability: &str,
    stress: &TemplateStressParams,
) -> Vec<String> {
    let capability_lower = capability.to_ascii_lowercase();
    let stress_terms = [
        "duplicate",
        "missing",
        "null",
        "boundary",
        "falsy",
        "fallback",
        "stress",
    ];
    let mut relevant: Vec<String> = evidence_summary
        .iter()
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .filter(|item| {
            let lower = item.to_ascii_lowercase();
            lower.contains(&capability_lower)
                || stress_terms.iter().any(|term| lower.contains(term))
        })
        .collect();
    if relevant.is_empty() {
        relevant = evidence_summary
            .iter()
            .map(|item| item.trim().to_string())
            .filter(|item| !item.is_empty())
            .collect();
    }
    if relevant.is_empty() {
        relevant = stress_reasons(stress);
    }
    relevant
}

fn normalize_suite_type(raw: &str) -> Result<String> {
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return Ok("daily_driver".to_string());
    }
    if SUITE_TYPES.contains(&normalized.as_str()) {
        Ok(normalized)
    } else {
        Err(anyhow!(
            "suite_type '{}' must be one of {:?}",
            raw,
            SUITE_TYPES
        ))
    }
}

fn normalize_task_count(raw: usize) -> usize {
    if raw == 0 {
        DEFAULT_TASK_COUNT
    } else {
        raw.clamp(MIN_TASK_COUNT, MAX_TASK_COUNT)
    }
}

fn generated_default_seed() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    let raw_seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0x9E37_79B9_7F4A_7C15);
    let masked = raw_seed & ((1u64 << 52) - 1);
    if masked == 0 {
        1
    } else {
        masked
    }
}

fn suite_type_weights(suite_type: &str) -> BTreeMap<String, f64> {
    let pairs: &[(&str, f64)] = match suite_type {
        "pain_points" => &[
            ("data_transformation", 0.15),
            ("business_logic", 0.25),
            ("debugging_repair", 0.35),
            ("repo_navigation", 0.15),
            ("constraint_adherence", 0.10),
        ],
        "expensive_work" => &[
            ("data_transformation", 0.15),
            ("business_logic", 0.30),
            ("debugging_repair", 0.20),
            ("repo_navigation", 0.20),
            ("constraint_adherence", 0.15),
        ],
        "context_efficiency" => &[
            ("data_transformation", 0.15),
            ("business_logic", 0.15),
            ("debugging_repair", 0.15),
            ("repo_navigation", 0.30),
            ("constraint_adherence", 0.25),
        ],
        _ => &[
            ("data_transformation", 0.25),
            ("business_logic", 0.25),
            ("debugging_repair", 0.25),
            ("repo_navigation", 0.125),
            ("constraint_adherence", 0.125),
        ],
    };
    pairs
        .iter()
        .map(|(capability, weight)| (capability.to_string(), *weight))
        .collect()
}

fn resolve_capability_weights(
    suite_type: &str,
    custom: Option<&BTreeMap<String, f64>>,
) -> BTreeMap<String, f64> {
    if let Some(custom) = custom {
        let mut resolved: BTreeMap<String, f64> = CAPABILITIES
            .iter()
            .map(|capability| (capability.to_string(), 0.0))
            .collect();
        let mut any_positive = false;
        for (key, value) in custom {
            if !value.is_finite() || *value <= 0.0 {
                continue;
            }
            let normalized = key.trim().to_ascii_lowercase();
            if normalized == "context_utilization" || normalized == "repo_reasoning" {
                if let Some(slot) = resolved.get_mut("repo_navigation") {
                    *slot += *value * 0.5;
                }
                if let Some(slot) = resolved.get_mut("constraint_adherence") {
                    *slot += *value * 0.5;
                }
                any_positive = true;
            } else if let Some(slot) = resolved.get_mut(&normalized) {
                *slot += *value;
                any_positive = true;
            }
        }
        if any_positive {
            let total: f64 = resolved.values().sum();
            if total > 0.0 && total.is_finite() {
                for value in resolved.values_mut() {
                    *value /= total;
                }
                return resolved;
            }
        }
    }
    suite_type_weights(suite_type)
}

fn allocate_capability_counts(
    weights: &BTreeMap<String, f64>,
    task_count: usize,
    rng: &mut SeededRng,
) -> BTreeMap<String, usize> {
    let mut counts: BTreeMap<String, usize> = CAPABILITIES
        .iter()
        .map(|capability| (capability.to_string(), 0usize))
        .collect();
    let positive: Vec<String> = CAPABILITIES
        .iter()
        .copied()
        .filter(|capability| weights.get(*capability).copied().unwrap_or(0.0) > 0.0)
        .map(|capability| capability.to_string())
        .collect();
    if positive.is_empty() || task_count == 0 {
        return counts;
    }
    let total_weight: f64 = positive
        .iter()
        .map(|capability| weights.get(capability).copied().unwrap_or(0.0))
        .sum();
    if total_weight <= 0.0 || !total_weight.is_finite() {
        return counts;
    }

    let mut assigned = 0usize;
    let mut remainders: Vec<(String, f64)> = Vec::new();
    for capability in &positive {
        let weight = weights.get(capability).copied().unwrap_or(0.0);
        let quota = (weight / total_weight) * task_count as f64;
        let floor = quota.floor() as usize;
        counts.insert(capability.clone(), floor);
        assigned += floor;
        remainders.push((capability.clone(), quota - quota.floor()));
    }

    let mut tie_order = positive.clone();
    rng.shuffle(&mut tie_order);
    let mut priority: BTreeMap<String, usize> = BTreeMap::new();
    for (idx, capability) in tie_order.into_iter().enumerate() {
        priority.insert(capability, idx);
    }
    remainders.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| priority.get(&a.0).cmp(&priority.get(&b.0)))
    });
    let mut idx = 0usize;
    while assigned < task_count && !remainders.is_empty() {
        let capability = remainders[idx % remainders.len()].0.clone();
        let current = counts.get(&capability).copied().unwrap_or(0);
        counts.insert(capability, current + 1);
        assigned += 1;
        idx += 1;
    }

    if task_count >= positive.len() {
        for capability in &positive {
            if counts.get(capability).copied().unwrap_or(0) == 0 {
                let mut donor: Option<String> = None;
                let mut donor_count = 1usize;
                for other in &positive {
                    let count = counts.get(other).copied().unwrap_or(0);
                    if count > donor_count {
                        donor_count = count;
                        donor = Some(other.clone());
                    }
                }
                if let Some(donor) = donor {
                    counts.insert(donor, donor_count - 1);
                    let current = counts.get(capability).copied().unwrap_or(0);
                    counts.insert(capability.clone(), current + 1);
                }
            }
        }
    }
    counts
}

fn pick_difficulty(suite_type: &str, rng: &mut SeededRng) -> &'static str {
    let choices: &'static [&'static str] = match suite_type {
        "pain_points" => &["easy", "medium", "medium", "hard"],
        "expensive_work" => &["medium", "hard", "hard", "hard"],
        "context_efficiency" => &["medium", "medium", "hard", "hard"],
        _ => &["easy", "easy", "medium", "medium", "hard"],
    };
    choices[rng.next_range(choices.len())]
}

#[derive(Debug, Clone)]
struct PlannedSlot {
    template_id: String,
    capability: String,
    difficulty: String,
    flavor: String,
    seed: u64,
}

fn build_planned_slots(
    weights: &BTreeMap<String, f64>,
    task_count: usize,
    suite_type: &str,
    base_seed: u64,
    rng: &mut SeededRng,
) -> Vec<PlannedSlot> {
    let counts = allocate_capability_counts(weights, task_count, rng);
    let mut template_slots: Vec<(String, String)> = Vec::new();
    for capability in CAPABILITIES.iter().copied() {
        let cap_count = counts.get(capability).copied().unwrap_or(0);
        if cap_count == 0 {
            continue;
        }
        let mut cap_specs: Vec<&TemplateSpec> = TEMPLATE_SPECS
            .iter()
            .filter(|spec| spec.capability == capability)
            .collect();
        if cap_specs.is_empty() {
            continue;
        }
        rng.shuffle(&mut cap_specs);
        for i in 0..cap_count {
            // Cycle through the shuffled templates so the exact same template
            // is never picked twice while another matching template is unused.
            let spec = cap_specs[i % cap_specs.len()];
            template_slots.push((spec.template_id.to_string(), spec.capability.to_string()));
        }
    }

    // Diversity pass: within a capability, replace duplicate template picks
    // with unused templates of the SAME capability. A slot is never moved to
    // a different capability, so the weighted capability counts from
    // allocate_capability_counts are preserved exactly. Previously this pass
    // could reassign a duplicate slot of the highest-weighted capability (for
    // example repo_navigation at 36%) to another capability just to cover a
    // missing template, inverting the requested weight proportionality.
    for capability in CAPABILITIES.iter().copied() {
        let cap_specs: Vec<&TemplateSpec> = TEMPLATE_SPECS
            .iter()
            .filter(|spec| spec.capability == capability)
            .collect();
        if cap_specs.len() <= 1 {
            continue;
        }
        let cap_slot_indices: Vec<usize> = template_slots
            .iter()
            .enumerate()
            .filter(|(_, item)| item.1.as_str() == capability)
            .map(|(idx, _)| idx)
            .collect();
        if cap_slot_indices.len() <= cap_specs.len() {
            // The modulo assignment above already used every template before
            // repeating one, so no duplicate exists to replace.
            continue;
        }
        for spec in &cap_specs {
            if template_slots
                .iter()
                .any(|item| item.0.as_str() == spec.template_id)
            {
                continue;
            }
            let duplicate_idx = cap_slot_indices.iter().copied().find(|&idx| {
                let template_id = template_slots[idx].0.as_str();
                template_slots
                    .iter()
                    .filter(|other| other.0.as_str() == template_id)
                    .count()
                    > 1
            });
            if let Some(idx) = duplicate_idx {
                template_slots[idx] = (spec.template_id.to_string(), spec.capability.to_string());
            }
        }
    }

    rng.shuffle(&mut template_slots);
    let mut slots: Vec<PlannedSlot> = Vec::with_capacity(template_slots.len());
    for (idx, (template_id, capability)) in template_slots.into_iter().enumerate() {
        let difficulty = pick_difficulty(suite_type, rng).to_string();
        let flavor = "standard".to_string();
        let idx_text = idx.to_string();
        let seed = derive_seed(
            &[
                "suite-slot",
                template_id.as_str(),
                difficulty.as_str(),
                flavor.as_str(),
                idx_text.as_str(),
            ],
            base_seed,
        );
        slots.push(PlannedSlot {
            template_id,
            capability,
            difficulty,
            flavor,
            seed,
        });
    }
    slots
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct FireworksSlotParam {
    slot: usize,
    difficulty: String,
    #[serde(default)]
    flavor: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
struct FireworksParamsResponse {
    slots: Vec<FireworksSlotParam>,
}

fn suite_params_schema(task_count: usize) -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["slots"],
        "properties": {
            "slots": {
                "type": "array",
                "minItems": task_count,
                "maxItems": task_count,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["slot", "difficulty", "flavor"],
                    "properties": {
                        "slot": {
                            "type": "integer",
                            "minimum": 0,
                            "maximum": task_count.saturating_sub(1)
                        },
                        "difficulty": {"type": "string", "enum": ["easy", "medium", "hard"]},
                        "flavor": {"type": "string", "minLength": 1, "maxLength": 48}
                    }
                }
            }
        }
    })
}

fn parse_model_json(content: &str) -> Result<Value> {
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
    serde_json::from_str(json_text).map_err(|_| anyhow!("model response is not valid JSON"))
}

async fn apply_fireworks_params(
    backend: &dyn SemanticBackend,
    model: &str,
    suite_type: &str,
    slots: &mut [PlannedSlot],
    base_seed: u64,
    cancel: &CancellationToken,
) -> Result<()> {
    if cancel.is_cancelled() {
        return Err(anyhow!("personalized suite generation cancelled"));
    }
    let schema = suite_params_schema(slots.len());
    let slot_summary: Vec<Value> = slots
        .iter()
        .enumerate()
        .map(|(idx, slot)| {
            json!({
                "slot": idx,
                "template_id": slot.template_id,
                "capability": slot.capability,
                "default_difficulty": slot.difficulty,
            })
        })
        .collect();
    let user_prompt = format!(
        "Choose difficulty and a short flavor parameter for each slot of a personalized benchmark suite.\nSuite type: {}\nBase seed: {}\nSlots:\n{}\nRules: difficulty must be easy, medium, or hard. flavor must be 1-48 characters and is a deterministic variant label. Return JSON only.",
        suite_type,
        base_seed,
        serde_json::to_string(&slot_summary)?
    );
    let request = CompletionRequest {
        model: model.to_string(),
        messages: vec![
            ChatMessage {
                role: "system".to_string(),
                content: "You parameterize a deterministic benchmark suite. You only choose difficulty and flavor labels. Rust generates all task inputs, oracles, and verification. Return JSON matching the schema.".to_string(),
            },
            ChatMessage {
                role: "user".to_string(),
                content: user_prompt,
            },
        ],
        schema_name: "personalized_suite_params".to_string(),
        schema,
        max_tokens: 2048,
        temperature: 0.2,
        task_key: "benchmark_generate_personalized".to_string(),
        allowed_event_ids: Vec::new(),
    };
    let response = backend.complete(request, cancel).await?;
    if cancel.is_cancelled() {
        return Err(anyhow!("personalized suite generation cancelled"));
    }
    let value = parse_model_json(&response.content)?;
    let parsed: FireworksParamsResponse = serde_json::from_value(value)
        .map_err(|e| anyhow!("Fireworks parameter response does not match schema: {e}"))?;
    let mut by_slot: BTreeMap<usize, FireworksSlotParam> = BTreeMap::new();
    for param in parsed.slots {
        by_slot.insert(param.slot, param);
    }
    for (idx, slot) in slots.iter_mut().enumerate() {
        if let Some(param) = by_slot.get(&idx) {
            let normalized_difficulty = match param.difficulty.trim().to_ascii_lowercase().as_str()
            {
                "easy" => "easy",
                "medium" => "medium",
                "hard" => "hard",
                _ => "",
            };
            if !normalized_difficulty.is_empty() {
                slot.difficulty = normalized_difficulty.to_string();
            }
            if let Some(flavor) = param
                .flavor
                .as_deref()
                .map(str::trim)
                .filter(|text| !text.is_empty())
            {
                slot.flavor = flavor.chars().take(48).collect();
            }
        }
        let idx_text = idx.to_string();
        let new_seed = derive_seed(
            &[
                "suite-slot",
                slot.template_id.as_str(),
                slot.difficulty.as_str(),
                slot.flavor.as_str(),
                idx_text.as_str(),
            ],
            base_seed,
        );
        slot.seed = new_seed;
    }
    Ok(())
}

pub async fn generate_personalized_suite(
    db: Arc<Mutex<Connection>>,
    backend: Option<&dyn SemanticBackend>,
    model: &str,
    req: &PersonalizedSuiteRequest,
    cancel: &CancellationToken,
) -> Result<BenchmarkDetail> {
    if cancel.is_cancelled() {
        return Err(anyhow!("personalized suite generation cancelled"));
    }
    let suite_type = normalize_suite_type(&req.suite_type)?;
    let task_count = normalize_task_count(req.task_count);
    let base_seed = req.seed.unwrap_or_else(generated_default_seed);
    let weights = resolve_capability_weights(&suite_type, req.capability_weights.as_ref());
    let fingerprint_method = normalize_fingerprint_method(req.fingerprint_method.as_deref());
    let fingerprint_hash = req
        .fingerprint_hash
        .clone()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            compute_fingerprint_hash(
                &weights,
                &suite_type,
                req.period_from.as_deref(),
                req.period_to.as_deref(),
                &fingerprint_method,
            )
        });
    let extracted_requirements: Vec<ExtractedTaskRequirements> =
        req.extracted_requirements.clone().unwrap_or_default();
    let mut effective_stress_params = match req.stress_params.clone() {
        Some(params) => params,
        None if !extracted_requirements.is_empty() => {
            stress_params_from_requirements(&extracted_requirements)
        }
        None => TemplateStressParams::default(),
    };
    if effective_stress_params.edge_cases.is_empty() && !extracted_requirements.is_empty() {
        let mut merged_edge_cases: BTreeSet<String> = BTreeSet::new();
        for requirement in &extracted_requirements {
            merged_edge_cases.extend(requirement.edge_cases.iter().cloned());
        }
        effective_stress_params.edge_cases = merged_edge_cases.into_iter().collect();
    }
    let evidence_summary: Vec<String> = req
        .evidence_summary
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(|item| item.trim().to_string())
        .filter(|item| !item.is_empty())
        .collect();
    let task_count_text = task_count.to_string();
    let mut rng = SeededRng::new(derive_seed(
        &[
            "personalized-suite",
            suite_type.as_str(),
            task_count_text.as_str(),
        ],
        base_seed,
    ));
    let mut slots = build_planned_slots(&weights, task_count, &suite_type, base_seed, &mut rng);
    if slots.len() != task_count {
        return Err(anyhow!(
            "internal error: planned {} slots for task_count {}",
            slots.len(),
            task_count
        ));
    }
    if req.use_fireworks_params {
        if let Some(backend) = backend {
            apply_fireworks_params(backend, model, &suite_type, &mut slots, base_seed, cancel)
                .await?;
        }
    }
    if cancel.is_cancelled() {
        return Err(anyhow!("personalized suite generation cancelled"));
    }

    let distinct_templates: usize = slots
        .iter()
        .map(|slot| slot.template_id.as_str())
        .collect::<BTreeSet<_>>()
        .len();

    let mut verified: Vec<(TemplateInstance, TemplateVerificationReport)> =
        Vec::with_capacity(slots.len());
    for slot in &slots {
        if cancel.is_cancelled() {
            return Err(anyhow!("personalized suite generation cancelled"));
        }
        let instance = instantiate_template_with_params(
            &slot.template_id,
            slot.seed,
            &slot.difficulty,
            Some(&effective_stress_params),
        )?;
        let report = verify_template_instance(&instance).with_context(|| {
            format!(
                "template '{}' failed self-verification for slot seed {}",
                slot.template_id, slot.seed
            )
        })?;
        verified.push((instance, report));
    }

    let mut realized_capability_counts: BTreeMap<String, usize> = CAPABILITIES
        .iter()
        .map(|capability| (capability.to_string(), 0usize))
        .collect();
    for (instance, _) in &verified {
        *realized_capability_counts
            .entry(instance.capability.clone())
            .or_insert(0) += 1;
    }

    let generation_manifest = json!({
        "fingerprint_method": fingerprint_method,
        "fingerprint_hash": fingerprint_hash,
        "period": {
            "from": req.period_from,
            "to": req.period_to,
        },
        "project_id": req.project_id,
        "suite_type": suite_type,
        "requested_capability_weights": weights,
        "realized_capability_counts": realized_capability_counts,
        "stress_params": effective_stress_params,
        "evidence_summary": evidence_summary,
        "extracted_requirements": extracted_requirements,
        "template_version": "1",
        "seed": base_seed,
    });

    let mut new_tasks: Vec<NewBenchmarkTask> = Vec::with_capacity(verified.len());
    for (idx, (instance, report)) in verified.iter().enumerate() {
        let slot = &slots[idx];
        let mut report_json = serde_json::to_value(report).unwrap_or_else(|_| json!({}));
        if let Some(obj) = report_json.as_object_mut() {
            obj.insert("passed".to_string(), json!(true));
            obj.insert("validation_status".to_string(), json!("validated"));
            obj.insert("distinct_templates".to_string(), json!(distinct_templates));
            obj.insert("suite_type".to_string(), json!(suite_type));
            obj.insert("slot".to_string(), json!(idx));
            obj.insert("flavor".to_string(), json!(slot.flavor));
            obj.insert("family".to_string(), json!(instance.family));
            obj.insert("capability".to_string(), json!(instance.capability));
        }
        let mut task = instance.task.clone();
        task.origin = Some("derived".to_string());
        task.validation_status = Some("validated".to_string());
        task.validation_report_json = Some(report_json.to_string());
        let task_evidence = relevant_evidence_for_task(
            &evidence_summary,
            &instance.capability,
            &effective_stress_params,
        );
        let matching_requirements: Vec<ExtractedTaskRequirements> = extracted_requirements
            .iter()
            .filter(|requirement| requirement_matches_template(requirement, &slot.template_id))
            .cloned()
            .collect();
        let mut task_evidence_refs: BTreeSet<String> = BTreeSet::new();
        let mut task_edge_cases: BTreeSet<String> = BTreeSet::new();
        let mut task_matched_session_count = 0usize;
        let mut task_prevalence_ratio = 0.0f64;
        for requirement in &matching_requirements {
            task_evidence_refs.extend(requirement.evidence_refs.iter().cloned());
            task_edge_cases.extend(requirement.edge_cases.iter().cloned());
            task_matched_session_count =
                task_matched_session_count.max(requirement.matched_session_count);
            task_prevalence_ratio = task_prevalence_ratio.max(requirement.prevalence_ratio);
        }
        let task_evidence_refs: Vec<String> = task_evidence_refs.into_iter().collect();
        let task_edge_cases: Vec<String> = task_edge_cases.into_iter().collect();
        let why_generated = json!({
            "fingerprint_method": fingerprint_method,
            "fingerprint_hash": fingerprint_hash,
            "capability": instance.capability,
            "template_id": slot.template_id,
            "suite_type": suite_type,
            "slot": idx,
            "seed": slot.seed,
            "period": {
                "from": req.period_from,
                "to": req.period_to,
            },
            "project_id": req.project_id,
            "requested_capability_weights": weights,
            "realized_capability_counts": realized_capability_counts,
            "stress_params": effective_stress_params,
            "evidence_summary": task_evidence,
            "extracted_requirements": matching_requirements,
            "evidence_refs": task_evidence_refs,
            "matched_session_count": task_matched_session_count,
            "prevalence_ratio": task_prevalence_ratio,
            "edge_cases": task_edge_cases,
            "template_version": "1",
        });
        if let Ok(mut spec_value) = serde_json::from_str::<Value>(&task.verification_spec_json) {
            if let Some(spec_obj) = spec_value.as_object_mut() {
                spec_obj.insert("why_generated".to_string(), why_generated);
                if let Ok(updated) = serde_json::to_string(&spec_value) {
                    task.verification_spec_json = updated;
                }
            }
        }
        new_tasks.push(task);
    }

    let benchmark_name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| name.to_string())
        .unwrap_or_else(|| format!("Personalized {suite_type} suite"));
    let description = format!(
        "Deterministic personalized '{}' suite with {} tasks across {} distinct templates (seed {}).\n\n{}{}",
        suite_type,
        new_tasks.len(),
        distinct_templates,
        base_seed,
        GENERATION_MANIFEST_MARKER,
        serde_json::to_string(&generation_manifest)?
    );
    let new_benchmark = NewBenchmark {
        name: benchmark_name,
        description: Some(description),
        version: Some("1".to_string()),
        origin: Some("derived".to_string()),
        language: Some("JSON".to_string()),
    };

    let conn = db.lock().map_err(|_| anyhow!("database lock poisoned"))?;
    let tx = conn.unchecked_transaction()?;
    let benchmark_id = create_benchmark(&tx, &new_benchmark)?;
    for task in &new_tasks {
        insert_task(&tx, benchmark_id, task)?;
    }
    tx.commit()?;
    get_benchmark_detail(&conn, benchmark_id)?
        .ok_or_else(|| anyhow!("personalized benchmark not found after insert"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::benchmarks::templates::{TEMPLATE_BUGGY_CONFIG_FALLBACK, TEMPLATE_UTC_RANGE_WINDOW};
    use crate::inference::{CompletionResponse, TokenUsage};
    use serde_json::json;
    use std::collections::BTreeSet;
    use std::future::Future;
    use std::pin::Pin;

    fn test_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../migrations/001_initial.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../../migrations/007_benchmarks_arena.sql"))
            .unwrap();
        conn
    }

    struct StaticBackend {
        content: String,
    }

    impl SemanticBackend for StaticBackend {
        fn backend_name(&self) -> &'static str {
            "static-test"
        }
        fn complete<'a>(
            &'a self,
            _request: CompletionRequest,
            _cancel: &'a CancellationToken,
        ) -> Pin<Box<dyn Future<Output = Result<CompletionResponse>> + Send + 'a>> {
            Box::pin(async move {
                Ok(CompletionResponse {
                    content: self.content.clone(),
                    usage: TokenUsage {
                        prompt_tokens: 10,
                        completion_tokens: 10,
                        total_tokens: 20,
                        estimated: true,
                    },
                    finish_reason: Some("stop".to_string()),
                    model: "mock".to_string(),
                    latency_ms: 1,
                    cost_usd: None,
                })
            })
        }
    }

    #[test]
    fn task_count_defaults_and_clamps() {
        assert_eq!(normalize_task_count(0), 12);
        assert_eq!(normalize_task_count(1), 4);
        assert_eq!(normalize_task_count(4), 4);
        assert_eq!(normalize_task_count(12), 12);
        assert_eq!(normalize_task_count(32), 32);
        assert_eq!(normalize_task_count(100), 32);
        assert_eq!(PersonalizedSuiteRequest::default().task_count, 12);
        assert_eq!(
            PersonalizedSuiteRequest::default().suite_type,
            "daily_driver"
        );
    }

    #[test]
    fn default_generated_seed_is_js_safe() {
        let seed = generated_default_seed();
        assert!(seed >= 1);
        assert!(seed < (1u64 << 52));
        assert!(seed < (1u64 << 53));
    }

    #[test]
    fn capability_weights_normalize_and_support_context_alias() {
        let mut custom = BTreeMap::new();
        custom.insert("context_utilization".to_string(), 2.0);
        custom.insert("business_logic".to_string(), 1.0);
        let weights = resolve_capability_weights("daily_driver", Some(&custom));
        let total: f64 = weights.values().sum();
        assert!((total - 1.0).abs() < 1e-9);
        assert!((weights.get("business_logic").copied().unwrap_or(0.0) - 1.0 / 3.0).abs() < 1e-9);
        assert!((weights.get("repo_navigation").copied().unwrap_or(0.0) - 1.0 / 3.0).abs() < 1e-9);
        assert!(
            (weights.get("constraint_adherence").copied().unwrap_or(0.0) - 1.0 / 3.0).abs() < 1e-9
        );
    }

    #[tokio::test]
    async fn personalized_suite_persists_validated_tasks_with_diversity() {
        let db = Arc::new(Mutex::new(test_db()));
        let req = PersonalizedSuiteRequest {
            name: Some("Daily driver test".to_string()),
            suite_type: "daily_driver".to_string(),
            task_count: 12,
            seed: Some(42),
            capability_weights: None,
            use_fireworks_params: false,
            fingerprint_method: None,
            fingerprint_hash: None,
            period_from: None,
            period_to: None,
            stress_params: None,
            evidence_summary: None,
            project_id: None,
            extracted_requirements: None,
        };
        let detail =
            generate_personalized_suite(db.clone(), None, "mock", &req, &CancellationToken::new())
                .await
                .unwrap();
        assert_eq!(detail.benchmark.origin, "derived");
        assert_eq!(detail.benchmark.version, "1");
        assert_eq!(detail.benchmark.task_count, 12);
        assert_eq!(detail.tasks.len(), 12);
        assert_eq!(detail.hidden_tests.len(), 12);
        assert!(detail
            .tasks
            .iter()
            .all(|task| task.validation_status == "validated"));
        assert!(detail.tasks.iter().all(|task| task.origin == "derived"));

        let mut template_ids: BTreeSet<String> = BTreeSet::new();
        for task in &detail.tasks {
            let report: Value = serde_json::from_str(&task.validation_report_json).unwrap();
            let template_id = report["template_id"].as_str().unwrap().to_string();
            assert!(report["seed"].as_u64().is_some());
            assert!(report["mutants_rejected"].as_u64().unwrap_or(0) >= 2);
            assert_eq!(report["mutants_rejected"], report["mutants_checked"]);
            assert_eq!(report["reference_passed"], json!(true));
            assert_eq!(report["task_validation_passed"], json!(true));
            assert_eq!(report["distinct_templates"], json!(8));
            template_ids.insert(template_id);
        }
        assert_eq!(template_ids.len(), 8);
    }

    #[tokio::test]
    async fn personalized_suite_uses_fireworks_params_when_requested() {
        let db = Arc::new(Mutex::new(test_db()));
        let slots: Vec<Value> = (0..8)
            .map(|idx| {
                json!({
                    "slot": idx,
                    "difficulty": "hard",
                    "flavor": format!("flavor-{idx}"),
                })
            })
            .collect();
        let backend = StaticBackend {
            content: json!({ "slots": slots }).to_string(),
        };
        let req = PersonalizedSuiteRequest {
            name: None,
            suite_type: "context_efficiency".to_string(),
            task_count: 8,
            seed: Some(7),
            capability_weights: None,
            use_fireworks_params: true,
            fingerprint_method: None,
            fingerprint_hash: None,
            period_from: None,
            period_to: None,
            stress_params: None,
            evidence_summary: None,
            project_id: None,
            extracted_requirements: None,
        };
        let detail = generate_personalized_suite(
            db,
            Some(&backend),
            "mock",
            &req,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(detail.tasks.len(), 8);
        assert!(detail
            .tasks
            .iter()
            .all(|task| task.difficulty.as_deref() == Some("hard")));
        assert!(detail
            .tasks
            .iter()
            .all(|task| task.validation_status == "validated"));
        for task in &detail.tasks {
            let report: Value = serde_json::from_str(&task.validation_report_json).unwrap();
            assert!(report["flavor"]
                .as_str()
                .unwrap_or("")
                .starts_with("flavor-"));
            assert!(report["mutants_rejected"].as_u64().unwrap_or(0) >= 2);
        }
    }

    #[tokio::test]
    async fn personalized_suite_respects_custom_weights_and_clamps_count() {
        let db = Arc::new(Mutex::new(test_db()));
        let mut custom = BTreeMap::new();
        custom.insert("debugging_repair".to_string(), 1.0);
        let req = PersonalizedSuiteRequest {
            name: Some("Debug only".to_string()),
            suite_type: "daily_driver".to_string(),
            task_count: 1,
            seed: Some(9),
            capability_weights: Some(custom),
            use_fireworks_params: false,
            fingerprint_method: None,
            fingerprint_hash: None,
            period_from: None,
            period_to: None,
            stress_params: None,
            evidence_summary: None,
            project_id: None,
            extracted_requirements: None,
        };
        let detail = generate_personalized_suite(db, None, "mock", &req, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(detail.tasks.len(), 4);
        assert!(detail
            .tasks
            .iter()
            .all(|task| task.category.as_deref() == Some("debugging_repair")));
        assert!(detail
            .tasks
            .iter()
            .all(|task| task.validation_status == "validated"));
    }

    fn parse_manifest(detail: &BenchmarkDetail) -> Value {
        let description = detail.benchmark.description.as_deref().unwrap_or("");
        let marker = GENERATION_MANIFEST_MARKER;
        let idx = description
            .find(marker)
            .unwrap_or_else(|| panic!("manifest marker missing from description: {description}"));
        let json_text = description[idx + marker.len()..].trim();
        serde_json::from_str(json_text).expect("manifest must be valid JSON")
    }

    #[tokio::test]
    async fn personalized_suite_preserves_semantic_refined_weights_and_manifest() {
        let db = Arc::new(Mutex::new(test_db()));
        let mut custom = BTreeMap::new();
        custom.insert("debugging_repair".to_string(), 3.0);
        custom.insert("business_logic".to_string(), 1.0);
        let req = PersonalizedSuiteRequest {
            name: Some("Semantic refined suite".to_string()),
            suite_type: "daily_driver".to_string(),
            task_count: 8,
            seed: Some(123),
            capability_weights: Some(custom),
            use_fireworks_params: false,
            fingerprint_method: Some("semantic_refined".to_string()),
            fingerprint_hash: Some("abc123def456".to_string()),
            period_from: Some("2026-01-01".to_string()),
            period_to: Some("2026-01-31".to_string()),
            stress_params: None,
            evidence_summary: Some(vec![
                "Frequent debugging friction observed in episodes".to_string()
            ]),
            project_id: None,
            extracted_requirements: None,
        };
        let detail = generate_personalized_suite(db, None, "mock", &req, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(detail.tasks.len(), 8);

        let debugging_tasks = detail
            .tasks
            .iter()
            .filter(|task| task.category.as_deref() == Some("debugging_repair"))
            .count();
        let business_tasks = detail
            .tasks
            .iter()
            .filter(|task| task.category.as_deref() == Some("business_logic"))
            .count();
        assert_eq!(debugging_tasks, 6);
        assert_eq!(business_tasks, 2);

        let manifest = parse_manifest(&detail);
        assert_eq!(manifest["fingerprint_method"], "semantic_refined");
        assert_eq!(manifest["fingerprint_hash"], "abc123def456");
        assert_eq!(manifest["suite_type"], "daily_driver");
        assert_eq!(manifest["period"]["from"], "2026-01-01");
        assert_eq!(manifest["period"]["to"], "2026-01-31");
        assert_eq!(manifest["template_version"], "1");
        assert_eq!(manifest["seed"], 123);
        assert!(
            (manifest["requested_capability_weights"]["debugging_repair"]
                .as_f64()
                .unwrap()
                - 0.75)
                .abs()
                < 1e-9
        );
        assert!(
            (manifest["requested_capability_weights"]["business_logic"]
                .as_f64()
                .unwrap()
                - 0.25)
                .abs()
                < 1e-9
        );
        assert_eq!(
            manifest["realized_capability_counts"]["debugging_repair"],
            6
        );
        assert_eq!(manifest["realized_capability_counts"]["business_logic"], 2);
        assert!(manifest["evidence_summary"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item.as_str().unwrap_or("").contains("debugging")));

        for task in &detail.tasks {
            let hidden = detail
                .hidden_tests
                .iter()
                .find(|hidden| hidden.task_id == task.id)
                .expect("hidden test for task");
            let spec: Value = serde_json::from_str(&hidden.verification_spec_json).unwrap();
            let why = &spec["why_generated"];
            assert_eq!(why["fingerprint_method"], "semantic_refined");
            assert_eq!(why["capability"], json!(task.category.clone()));
            assert!(why["evidence_summary"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item.as_str().unwrap_or("").contains("debugging")));
        }
    }

    #[tokio::test]
    async fn personalized_suite_records_stress_params_in_manifest_and_tasks() {
        let db = Arc::new(Mutex::new(test_db()));
        let stress = TemplateStressParams {
            duplicate_boost: true,
            missing_field_boost: true,
            boundary_boost: false,
            falsy_boost: true,
            edge_cases: Vec::new(),
        };
        let req = PersonalizedSuiteRequest {
            name: Some("Stress suite".to_string()),
            suite_type: "daily_driver".to_string(),
            task_count: 8,
            seed: Some(77),
            capability_weights: None,
            use_fireworks_params: false,
            fingerprint_method: Some("deterministic".to_string()),
            fingerprint_hash: None,
            period_from: None,
            period_to: None,
            stress_params: Some(stress),
            evidence_summary: Some(vec![
                "Duplicate-record stress boost enabled".to_string(),
                "Missing-field stress boost enabled".to_string(),
            ]),
            project_id: None,
            extracted_requirements: None,
        };
        let detail = generate_personalized_suite(db, None, "mock", &req, &CancellationToken::new())
            .await
            .unwrap();
        let manifest = parse_manifest(&detail);
        assert_eq!(manifest["fingerprint_method"], "deterministic");
        let hash = manifest["fingerprint_hash"].as_str().unwrap_or("");
        assert_eq!(hash.len(), 64);
        assert!(hash.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(manifest["stress_params"]["duplicate_boost"], true);
        assert_eq!(manifest["stress_params"]["missing_field_boost"], true);
        assert_eq!(manifest["stress_params"]["boundary_boost"], false);
        assert_eq!(manifest["stress_params"]["falsy_boost"], true);
        assert!(manifest["evidence_summary"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item.as_str().unwrap_or("").contains("Duplicate-record")));

        for hidden in &detail.hidden_tests {
            let spec: Value = serde_json::from_str(&hidden.verification_spec_json).unwrap();
            let why = &spec["why_generated"];
            assert_eq!(why["stress_params"]["duplicate_boost"], true);
            assert_eq!(why["stress_params"]["missing_field_boost"], true);
            assert_eq!(why["stress_params"]["boundary_boost"], false);
            assert_eq!(why["stress_params"]["falsy_boost"], true);
            assert_eq!(why["fingerprint_method"], "deterministic");
            assert!(why["evidence_summary"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item.as_str().unwrap_or("").contains("stress")));
        }
    }

    fn seed_project_history_db() -> (Connection, i64, i64) {
        let conn = test_db();
        conn.execute(
            "INSERT INTO projects (name, root_path, created_at, updated_at)
             VALUES ('Project A', '/tmp/project-a', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        let project_a = conn.last_insert_rowid();
        conn.execute(
            "INSERT INTO projects (name, root_path, created_at, updated_at)
             VALUES ('Project B', '/tmp/project-b', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        let project_b = conn.last_insert_rowid();

        for (sid, project_id, started_at, title) in [
            (
                "sA1",
                project_a,
                "2026-01-02T10:00:00Z",
                "UTC window aggregation",
            ),
            (
                "sA2",
                project_a,
                "2026-01-03T10:00:00Z",
                "Midnight dedup repair",
            ),
            (
                "sB1",
                project_b,
                "2026-01-04T10:00:00Z",
                "Falsy config fallback",
            ),
            (
                "sB2",
                project_b,
                "2026-01-05T10:00:00Z",
                "Missing field schema parse",
            ),
        ] {
            conn.execute(
                "INSERT INTO sessions (id, source_name, project_id, started_at, ended_at, title)
                 VALUES (?1, 'claude_code', ?2, ?3, ?3, ?4)",
                rusqlite::params![sid, project_id, started_at, title],
            )
            .unwrap();
        }

        for (project_id, title, objective, session_id) in [
            (
                project_a,
                "Aggregate UTC date range window across midnight",
                "Deduplicate duplicate event IDs before UTC window aggregation",
                "sA1",
            ),
            (
                project_a,
                "Fix midnight UTC boundary window",
                "Deduplicate duplicate rows and apply inclusive date range window boundaries in UTC",
                "sA2",
            ),
            (
                project_b,
                "Repair falsy config fallback and missing field schema",
                "Preserve falsy empty string and zero value override in fallback handling and handle KeyError NoneType missing field null values",
                "sB1",
            ),
            (
                project_b,
                "Handle missing field schema parse and falsy override",
                "Handle KeyError NoneType missing field and null values during schema parse while preserving falsy empty string override",
                "sB2",
            ),
        ] {
            conn.execute(
                "INSERT INTO tasks (project_id, title, objective, created_at, updated_at)
                 VALUES (?1, ?2, ?3, '2026-01-06T00:00:00Z', '2026-01-06T00:00:00Z')",
                rusqlite::params![project_id, title, objective],
            )
            .unwrap();
            let task_id = conn.last_insert_rowid();
            conn.execute(
                "INSERT INTO task_sessions (task_id, session_id) VALUES (?1, ?2)",
                rusqlite::params![task_id, session_id],
            )
            .unwrap();
        }
        (conn, project_a, project_b)
    }

    fn why_for_template(detail: &BenchmarkDetail, template_id: &str) -> Value {
        for task in &detail.tasks {
            let report: Value = serde_json::from_str(&task.validation_report_json).unwrap();
            if report["template_id"].as_str() == Some(template_id) {
                let hidden = detail
                    .hidden_tests
                    .iter()
                    .find(|hidden| hidden.task_id == task.id)
                    .expect("hidden test for task");
                let spec: Value = serde_json::from_str(&hidden.verification_spec_json).unwrap();
                return spec["why_generated"].clone();
            }
        }
        panic!("no generated task for template {template_id}");
    }

    #[tokio::test]
    async fn project_history_produces_distinct_requirements_and_generated_suites() {
        let (conn, project_a, project_b) = seed_project_history_db();
        let (params_a, requirements_a, evidence_a) =
            crate::benchmarks::api::extract_grounded_task_requirements(
                &conn,
                Some(project_a),
                None,
                None,
            )
            .unwrap();
        let (params_b, requirements_b, evidence_b) =
            crate::benchmarks::api::extract_grounded_task_requirements(
                &conn,
                Some(project_b),
                None,
                None,
            )
            .unwrap();

        assert_ne!(params_a, params_b);
        assert_ne!(requirements_a, requirements_b);
        assert!(params_a.duplicate_boost && params_a.boundary_boost);
        assert!(!params_a.missing_field_boost && !params_a.falsy_boost);
        assert!(params_b.missing_field_boost && params_b.falsy_boost);
        assert!(!params_b.duplicate_boost && !params_b.boundary_boost);
        assert_ne!(evidence_a, evidence_b);

        let db = Arc::new(Mutex::new(conn));
        let req_a = PersonalizedSuiteRequest {
            name: Some("Project A suite".to_string()),
            suite_type: "daily_driver".to_string(),
            task_count: 12,
            seed: Some(42),
            capability_weights: None,
            use_fireworks_params: false,
            fingerprint_method: None,
            fingerprint_hash: None,
            period_from: None,
            period_to: None,
            stress_params: Some(params_a),
            evidence_summary: Some(evidence_a),
            project_id: Some(project_a),
            extracted_requirements: Some(requirements_a),
        };
        let req_b = PersonalizedSuiteRequest {
            name: Some("Project B suite".to_string()),
            suite_type: "daily_driver".to_string(),
            task_count: 12,
            seed: Some(42),
            capability_weights: None,
            use_fireworks_params: false,
            fingerprint_method: None,
            fingerprint_hash: None,
            period_from: None,
            period_to: None,
            stress_params: Some(params_b),
            evidence_summary: Some(evidence_b),
            project_id: Some(project_b),
            extracted_requirements: Some(requirements_b),
        };
        let detail_a = generate_personalized_suite(
            db.clone(),
            None,
            "mock",
            &req_a,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        let detail_b = generate_personalized_suite(
            db.clone(),
            None,
            "mock",
            &req_b,
            &CancellationToken::new(),
        )
        .await
        .unwrap();

        let differing_prompts = detail_a
            .tasks
            .iter()
            .zip(detail_b.tasks.iter())
            .filter(|(a, b)| a.prompt != b.prompt)
            .count();
        let differing_specs = {
            let guard = db.lock().unwrap();
            detail_a
                .tasks
                .iter()
                .zip(detail_b.tasks.iter())
                .filter(|(a, b)| {
                    let sa: String = guard
                        .query_row(
                            "SELECT verification_spec_json FROM benchmark_tasks WHERE id = ?1",
                            [a.id],
                            |row| row.get(0),
                        )
                        .unwrap();
                    let sb: String = guard
                        .query_row(
                            "SELECT verification_spec_json FROM benchmark_tasks WHERE id = ?1",
                            [b.id],
                            |row| row.get(0),
                        )
                        .unwrap();
                    sa != sb
                })
                .count()
        };
        assert!(
            differing_prompts > 0,
            "project-specific requirements must change generated task prompts"
        );
        assert!(
            differing_specs > 0,
            "project-specific requirements must change generated task parameters"
        );

        let manifest_a = parse_manifest(&detail_a);
        let manifest_b = parse_manifest(&detail_b);
        assert_eq!(manifest_a["project_id"], project_a);
        assert_eq!(manifest_b["project_id"], project_b);
        assert!(!manifest_a["extracted_requirements"]
            .as_array()
            .unwrap()
            .is_empty());
        assert!(!manifest_b["extracted_requirements"]
            .as_array()
            .unwrap()
            .is_empty());
        assert_ne!(
            manifest_a["extracted_requirements"],
            manifest_b["extracted_requirements"]
        );
        assert!(manifest_a["stress_params"]["edge_cases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value.as_str() == Some("session_crosses_midnight")));
        assert!(manifest_b["stress_params"]["edge_cases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value.as_str() == Some("empty_string_override")));

        let why_a = why_for_template(&detail_a, TEMPLATE_UTC_RANGE_WINDOW);
        assert_eq!(why_a["matched_session_count"], 2);
        assert!((why_a["prevalence_ratio"].as_f64().unwrap() - 1.0).abs() < 1e-9);
        assert!(why_a["evidence_refs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value.as_str() == Some("session:sA1")));
        assert!(why_a["edge_cases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value.as_str() == Some("session_crosses_midnight")));
        assert!(!why_a["extracted_requirements"]
            .as_array()
            .unwrap()
            .is_empty());

        let why_b = why_for_template(&detail_b, TEMPLATE_BUGGY_CONFIG_FALLBACK);
        assert_eq!(why_b["matched_session_count"], 2);
        assert!((why_b["prevalence_ratio"].as_f64().unwrap() - 1.0).abs() < 1e-9);
        assert!(why_b["evidence_refs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value.as_str() == Some("session:sB1")));
        assert!(why_b["edge_cases"]
            .as_array()
            .unwrap()
            .iter()
            .any(|value| value.as_str() == Some("empty_string_override")));
        assert!(!why_b["extracted_requirements"]
            .as_array()
            .unwrap()
            .is_empty());
    }
}
