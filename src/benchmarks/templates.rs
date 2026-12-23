//! Deterministic, seeded, parameterized benchmark templates.
//!
//! Every template is pure Rust: it derives all inputs, the exact expected JSON
//! oracle, and at least two realistic mutant outputs from `(template_id, seed,
//! difficulty)`. `verify_template_instance` is the self-verification gate: the
//! reference solution must pass and every mutant must fail.

use anyhow::{anyhow, Result};
use chrono::{Duration as ChronoDuration, NaiveDate};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet};

use crate::benchmarks::schema::{
    constraints_to_json, now_rfc3339, BenchmarkTaskFull, NewBenchmarkTask,
};
use crate::benchmarks::verifiers::{validate_task_parts, verify_task};

pub const TEMPLATE_CSV_SCHEMA_NORMALIZE: &str = "csv_schema_normalize";
pub const TEMPLATE_NESTED_JSON_ROLLUP: &str = "nested_json_rollup";
pub const TEMPLATE_UTC_RANGE_WINDOW: &str = "utc_range_window";
pub const TEMPLATE_RANK_FILTER_TIEBREAK: &str = "rank_filter_tiebreak";
pub const TEMPLATE_BUGGY_CONFIG_FALLBACK: &str = "buggy_config_fallback";
pub const TEMPLATE_BUGGY_STATE_MACHINE: &str = "buggy_state_machine";
pub const TEMPLATE_MINI_REPO_LOCALIZATION: &str = "mini_repo_localization";
pub const TEMPLATE_CONSTRAINT_PRESERVING_EDIT: &str = "constraint_preserving_edit";

pub const FAMILY_DATA_TRANSFORMATION: &str = "data_transformation";
pub const FAMILY_BUSINESS_LOGIC: &str = "business_logic";
pub const FAMILY_DEBUGGING_REPAIR: &str = "debugging_repair";
pub const FAMILY_REPO_NAVIGATION: &str = "repo_navigation";

pub const CAPABILITIES: &[&str] = &[
    "data_transformation",
    "business_logic",
    "debugging_repair",
    "repo_navigation",
    "constraint_adherence",
];

// Only the test data uses this.
#[cfg_attr(not(debug_assertions), allow(dead_code))]
pub const TEMPLATE_IDS: &[&str] = &[
    TEMPLATE_CSV_SCHEMA_NORMALIZE,
    TEMPLATE_NESTED_JSON_ROLLUP,
    TEMPLATE_UTC_RANGE_WINDOW,
    TEMPLATE_RANK_FILTER_TIEBREAK,
    TEMPLATE_BUGGY_CONFIG_FALLBACK,
    TEMPLATE_BUGGY_STATE_MACHINE,
    TEMPLATE_MINI_REPO_LOCALIZATION,
    TEMPLATE_CONSTRAINT_PRESERVING_EDIT,
];

#[derive(Debug, Clone, Copy)]
pub struct TemplateSpec {
    pub template_id: &'static str,
    #[allow(dead_code)]
    pub title: &'static str,
    pub family: &'static str,
    pub capability: &'static str,
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    pub summary: &'static str,
}

pub const TEMPLATE_SPECS: &[TemplateSpec] = &[
    TemplateSpec {
        template_id: TEMPLATE_CSV_SCHEMA_NORMALIZE,
        title: "Normalize mixed-format CSV rows",
        family: FAMILY_DATA_TRANSFORMATION,
        capability: "data_transformation",
        summary: "Normalize mixed date formats, preserve missing cells as null, deduplicate ids keeping first occurrence.",
    },
    TemplateSpec {
        template_id: TEMPLATE_NESTED_JSON_ROLLUP,
        title: "Roll up multi-day UTC token events",
        family: FAMILY_DATA_TRANSFORMATION,
        capability: "data_transformation",
        summary: "Roll up multi-day UTC token events by date and model with unknown bucket, dedupe, and cache-safe input totals.",
    },
    TemplateSpec {
        template_id: TEMPLATE_UTC_RANGE_WINDOW,
        title: "Aggregate inclusive UTC date windows",
        family: FAMILY_BUSINESS_LOGIC,
        capability: "business_logic",
        summary: "Clip out-of-order UTC records to inclusive [from, to] windows with zero-safe empty results.",
    },
    TemplateSpec {
        template_id: TEMPLATE_RANK_FILTER_TIEBREAK,
        title: "Filter and rank candidates with tie breaks",
        family: FAMILY_BUSINESS_LOGIC,
        capability: "business_logic",
        summary: "Filter by minimum samples and rank by pass_rate desc, cost_per_pass asc, id asc with null zero-denominator handling.",
    },
    TemplateSpec {
        template_id: TEMPLATE_BUGGY_CONFIG_FALLBACK,
        title: "Repair falsy config fallback semantics",
        family: FAMILY_DEBUGGING_REPAIR,
        capability: "debugging_repair",
        summary: "Repair truthiness-based config fallback so 0, false, and empty string are preserved.",
    },
    TemplateSpec {
        template_id: TEMPLATE_BUGGY_STATE_MACHINE,
        title: "Trace repaired state machine transitions",
        family: FAMILY_DEBUGGING_REPAIR,
        capability: "debugging_repair",
        summary: "Repair state transition, role, idempotency, and stale-edit invalidation guards.",
    },
    TemplateSpec {
        template_id: TEMPLATE_MINI_REPO_LOCALIZATION,
        title: "Localize root cause in miniature repository",
        family: FAMILY_REPO_NAVIGATION,
        capability: "repo_navigation",
        summary: "Localize a root cause in a miniature repository with distractors and identify callers plus invariant.",
    },
    TemplateSpec {
        template_id: TEMPLATE_CONSTRAINT_PRESERVING_EDIT,
        title: "Configuration constraint reasoning",
        family: FAMILY_REPO_NAVIGATION,
        capability: "constraint_adherence",
        summary: "Apply a provider routing change while preserving all AGENTS.md invariants.",
    },
];

pub fn template_spec(template_id: &str) -> Option<&'static TemplateSpec> {
    TEMPLATE_SPECS
        .iter()
        .find(|spec| spec.template_id == template_id)
}

// Only the test data uses this.
#[cfg_attr(not(debug_assertions), allow(dead_code))]
pub fn template_ids() -> Vec<&'static str> {
    TEMPLATE_IDS.to_vec()
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MutantCase {
    pub name: String,
    pub bad_output: String,
}

#[derive(Debug, Clone)]
pub struct TemplateInstance {
    pub template_id: String,
    pub family: String,
    pub capability: String,
    pub seed: u64,
    pub difficulty: String,
    pub task: NewBenchmarkTask,
    pub mutants: Vec<MutantCase>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MutantVerification {
    pub name: String,
    pub passed: bool,
    pub rejected: bool,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TemplateVerificationReport {
    pub template_id: String,
    pub seed: u64,
    pub difficulty: String,
    pub reference_passed: bool,
    pub reference_reason: String,
    pub mutants_checked: usize,
    pub mutants_rejected: usize,
    pub mutant_results: Vec<MutantVerification>,
    pub task_validation_passed: bool,
    pub task_validation_errors: Vec<String>,
    pub errors: Vec<String>,
}

/// Deterministic splitmix64 PRNG with zero extra crate dependencies.
#[derive(Debug, Clone)]
pub struct SeededRng {
    state: u64,
}

impl SeededRng {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn next_range(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            return 0;
        }
        (self.next_u64() % bound as u64) as usize
    }

    pub fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        let idx = self.next_range(items.len());
        &items[idx]
    }

    pub fn shuffle<T>(&mut self, items: &mut [T]) {
        if items.len() <= 1 {
            return;
        }
        for i in (1..items.len()).rev() {
            let j = self.next_range(i + 1);
            items.swap(i, j);
        }
    }
}

pub fn fnv1a64(text: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in text.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    }
    hash
}

pub fn derive_seed(parts: &[&str], seed: u64) -> u64 {
    let mut state = seed ^ 0x9E37_79B9_7F4A_7C15;
    for part in parts {
        state ^= fnv1a64(part);
        state = state.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        state ^= state >> 29;
    }
    let mut rng = SeededRng::new(state);
    rng.next_u64()
}

fn normalize_difficulty(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "easy" => "easy",
        "hard" => "hard",
        _ => "medium",
    }
}

fn difficulty_index(difficulty: &str) -> usize {
    match difficulty {
        "easy" => 0,
        "hard" => 2,
        _ => 1,
    }
}

fn safe_date(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day)
        .unwrap_or_else(|| NaiveDate::from_ymd_opt(2026, 1, 1).expect("valid fallback date"))
}

fn value_str(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn value_i64(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn mutant_from_value(name: &str, value: &Value) -> MutantCase {
    MutantCase {
        name: name.to_string(),
        bad_output: serde_json::to_string_pretty(value).unwrap_or_else(|_| "{}".to_string()),
    }
}

#[allow(clippy::too_many_arguments)]
fn make_instance(
    spec: &TemplateSpec,
    seed: u64,
    difficulty: &str,
    title: String,
    prompt: String,
    starter_code: Option<String>,
    constraints: Vec<String>,
    expected: Value,
    mutants: Vec<MutantCase>,
) -> TemplateInstance {
    let reference_solution =
        serde_json::to_string_pretty(&expected).unwrap_or_else(|_| "{}".to_string());
    let verification_spec_json = serde_json::to_string(&json!({ "expected": expected }))
        .unwrap_or_else(|_| "{}".to_string());
    let task = NewBenchmarkTask {
        title,
        category: Some(spec.capability.to_string()),
        difficulty: Some(difficulty.to_string()),
        origin: Some("derived".to_string()),
        source_session_id: None,
        prompt,
        starter_code,
        constraints_json: Some(constraints_to_json(&constraints)),
        verification_type: "json_compare".to_string(),
        verification_spec_json,
        reference_solution: Some(reference_solution),
        validation_status: Some("draft".to_string()),
        validation_report_json: Some("{}".to_string()),
    };
    TemplateInstance {
        template_id: spec.template_id.to_string(),
        family: spec.family.to_string(),
        capability: spec.capability.to_string(),
        seed,
        difficulty: difficulty.to_string(),
        task,
        mutants,
    }
}

fn task_full_from_new(task: &NewBenchmarkTask) -> BenchmarkTaskFull {
    BenchmarkTaskFull {
        id: 0,
        benchmark_id: 0,
        title: task.title.clone(),
        category: task.category.clone(),
        difficulty: task.difficulty.clone(),
        origin: task.origin.clone().unwrap_or_else(|| "derived".to_string()),
        source_session_id: task.source_session_id.clone(),
        prompt: task.prompt.clone(),
        starter_code: task.starter_code.clone(),
        constraints_json: task
            .constraints_json
            .clone()
            .unwrap_or_else(|| "[]".to_string()),
        verification_type: task.verification_type.clone(),
        verification_spec_json: task.verification_spec_json.clone(),
        reference_solution: task.reference_solution.clone(),
        validation_status: task
            .validation_status
            .clone()
            .unwrap_or_else(|| "draft".to_string()),
        validation_report_json: task
            .validation_report_json
            .clone()
            .unwrap_or_else(|| "{}".to_string()),
        created_at: now_rfc3339(),
    }
}

/// Self-verification gate: the reference must pass `verify_task`, every mutant
/// must fail `verify_task`, and the task must pass `validate_task_parts`.
pub fn verify_template_instance(instance: &TemplateInstance) -> Result<TemplateVerificationReport> {
    if instance.mutants.len() < 2 {
        return Err(anyhow!(
            "template '{}' must provide at least 2 mutants",
            instance.template_id
        ));
    }
    let full = task_full_from_new(&instance.task);
    let reference = instance.task.reference_solution.clone().unwrap_or_default();
    let reference_outcome = verify_task(&full, &reference);
    let mut errors: Vec<String> = Vec::new();
    if !reference_outcome.passed {
        errors.push(format!(
            "reference_solution failed verification: {}",
            reference_outcome.reason
        ));
    }

    let mut mutant_results = Vec::with_capacity(instance.mutants.len());
    let mut mutants_rejected = 0usize;
    for mutant in &instance.mutants {
        let outcome = verify_task(&full, &mutant.bad_output);
        let rejected = !outcome.passed;
        if rejected {
            mutants_rejected += 1;
        } else {
            errors.push(format!(
                "mutant '{}' unexpectedly passed verification: {}",
                mutant.name, outcome.reason
            ));
        }
        mutant_results.push(MutantVerification {
            name: mutant.name.clone(),
            passed: outcome.passed,
            rejected,
            reason: outcome.reason,
        });
    }

    let validation = validate_task_parts(
        &instance.task.prompt,
        instance.task.starter_code.as_deref(),
        &instance.task.verification_type,
        &instance.task.verification_spec_json,
        instance.task.reference_solution.as_deref(),
    );
    let mut task_validation_errors = validation.errors.clone();
    for check in &validation.checks {
        if !check.passed {
            task_validation_errors.push(format!("{}: {}", check.name, check.details));
        }
    }
    if !validation.passed {
        errors.push("task failed validate_task_parts checks".to_string());
    }

    let report = TemplateVerificationReport {
        template_id: instance.template_id.clone(),
        seed: instance.seed,
        difficulty: instance.difficulty.clone(),
        reference_passed: reference_outcome.passed,
        reference_reason: reference_outcome.reason,
        mutants_checked: instance.mutants.len(),
        mutants_rejected,
        mutant_results,
        task_validation_passed: validation.passed,
        task_validation_errors,
        errors,
    };
    if !report.errors.is_empty() {
        return Err(anyhow!(
            "template '{}' seed {} failed self-verification: {}",
            report.template_id,
            report.seed,
            report.errors.join("; ")
        ));
    }
    Ok(report)
}

/// Evidence-backed stress knobs applied while instantiating a template.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TemplateStressParams {
    #[serde(default)]
    pub duplicate_boost: bool,
    #[serde(default)]
    pub missing_field_boost: bool,
    #[serde(default)]
    pub boundary_boost: bool,
    #[serde(default)]
    pub falsy_boost: bool,
    #[serde(default)]
    pub edge_cases: Vec<String>,
}

fn has_edge_case(params: Option<&TemplateStressParams>, name: &str) -> bool {
    params
        .map(|params| {
            params
                .edge_cases
                .iter()
                .any(|edge| edge.trim().eq_ignore_ascii_case(name))
        })
        .unwrap_or(false)
}

/// Instantiate one template deterministically from `(template_id, seed, difficulty)`.
// Only the test data uses this.
#[cfg_attr(not(debug_assertions), allow(dead_code))]
pub fn instantiate_template(
    template_id: &str,
    seed: u64,
    difficulty: &str,
) -> Result<TemplateInstance> {
    instantiate_template_with_params(template_id, seed, difficulty, None)
}

/// Instantiate one template deterministically with optional evidence-backed stress boosts.
pub fn instantiate_template_with_params(
    template_id: &str,
    seed: u64,
    difficulty: &str,
    params: Option<&TemplateStressParams>,
) -> Result<TemplateInstance> {
    let difficulty = normalize_difficulty(difficulty);
    match template_id {
        TEMPLATE_CSV_SCHEMA_NORMALIZE => build_csv_schema_normalize(seed, difficulty),
        TEMPLATE_NESTED_JSON_ROLLUP => build_nested_json_rollup(seed, difficulty, params),
        TEMPLATE_UTC_RANGE_WINDOW => build_utc_range_window(seed, difficulty, params),
        TEMPLATE_RANK_FILTER_TIEBREAK => build_rank_filter_tiebreak(seed, difficulty),
        TEMPLATE_BUGGY_CONFIG_FALLBACK => build_buggy_config_fallback(seed, difficulty, params),
        TEMPLATE_BUGGY_STATE_MACHINE => build_buggy_state_machine(seed, difficulty),
        TEMPLATE_MINI_REPO_LOCALIZATION => build_mini_repo_localization(seed, difficulty),
        TEMPLATE_CONSTRAINT_PRESERVING_EDIT => build_constraint_preserving_edit(seed, difficulty),
        other => Err(anyhow!("unknown template_id '{other}'")),
    }
}

// ---------------------------------------------------------------------------
// Family 1: Structured Data
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct CsvRow {
    id: String,
    name: Option<String>,
    date_input: String,
    date_iso: String,
    score: Option<i64>,
    notes: Option<String>,
}

fn format_csv_date(date: NaiveDate, style: usize) -> String {
    let year = date.format("%Y").to_string();
    let month = date.format("%m").to_string();
    let day = date.format("%d").to_string();
    match style % 3 {
        0 => format!("{year}/{month}/{day}"),
        1 => format!("{day}-{month}-{year}"),
        _ => format!("{year}-{month}-{day}"),
    }
}

fn build_csv_schema_normalize(seed: u64, difficulty: &str) -> Result<TemplateInstance> {
    let spec = template_spec(TEMPLATE_CSV_SCHEMA_NORMALIZE)
        .ok_or_else(|| anyhow!("missing template spec"))?;
    let mut rng = SeededRng::new(derive_seed(
        &[TEMPLATE_CSV_SCHEMA_NORMALIZE, difficulty],
        seed,
    ));
    let diff_idx = difficulty_index(difficulty);
    let unique_count = 4 + diff_idx * 2; // 4, 6, 8
    let dup_count = 1 + diff_idx; // 1, 2, 3
    let names = ["Ava", "Noah", "Mia", "Liam", "Zoe", "Eli", "Ivy", "Owen"];
    let notes_pool = ["ok", "follow-up", "vip", "trial"];
    let base_id = 100 + rng.next_range(500) as i64;

    let mut unique_rows: Vec<CsvRow> = Vec::new();
    for i in 0..unique_count {
        let id = format!("u{}", base_id + i as i64 * 3);
        let name = if i % 5 == 3 {
            None
        } else {
            Some(rng.pick(&names).to_string())
        };
        let year = 2023 + rng.next_range(3) as i32;
        let month = 1 + rng.next_range(12) as u32;
        let day = 1 + rng.next_range(28) as u32;
        let date = safe_date(year, month, day);
        let style = i % 3;
        let date_input = format_csv_date(date, style);
        let date_iso = date.to_string();
        let score = if i % 4 == 1 {
            None
        } else {
            Some(10 + rng.next_range(90) as i64)
        };
        let notes = if i % 3 == 2 {
            None
        } else {
            Some(rng.pick(&notes_pool).to_string())
        };
        unique_rows.push(CsvRow {
            id,
            name,
            date_input,
            date_iso,
            score,
            notes,
        });
    }

    let mut input_rows = unique_rows.clone();
    for _ in 0..dup_count {
        let source_idx = rng.next_range(unique_rows.len());
        let original = &unique_rows[source_idx];
        let mut dup_name = rng.pick(&names).to_string();
        if Some(&dup_name) == original.name.as_ref() {
            dup_name = "Duplicate".to_string();
        }
        let dup_date = safe_date(
            2022,
            1 + rng.next_range(12) as u32,
            1 + rng.next_range(28) as u32,
        );
        let dup_style = (rng.next_range(3) + 1) % 3;
        let dup = CsvRow {
            id: original.id.clone(),
            name: Some(dup_name),
            date_input: format_csv_date(dup_date, dup_style),
            date_iso: dup_date.to_string(),
            score: Some(original.score.unwrap_or(10) + 5),
            notes: Some("duplicate".to_string()),
        };
        let original_pos = input_rows
            .iter()
            .position(|row| row.id == original.id)
            .unwrap_or(0);
        let pos = original_pos + 1 + rng.next_range(input_rows.len() - original_pos);
        input_rows.insert(pos, dup);
    }

    let mut csv = String::from("id,name,signup_date,score,notes");
    for row in &input_rows {
        csv.push('\n');
        let name_cell = row.name.as_deref().unwrap_or("");
        let score_cell = row.score.map(|s| s.to_string()).unwrap_or_default();
        let notes_cell = row.notes.as_deref().unwrap_or("");
        csv.push_str(&format!(
            "{},{},{},{},{}",
            row.id, name_cell, row.date_input, score_cell, notes_cell
        ));
    }

    let expected = build_csv_output(&input_rows, false, false, false);
    let mutants = vec![
        mutant_from_value(
            "keep_last_duplicate",
            &build_csv_output(&input_rows, true, false, false),
        ),
        mutant_from_value(
            "missing_as_empty_string",
            &build_csv_output(&input_rows, false, true, false),
        ),
        mutant_from_value(
            "unnormalized_dates",
            &build_csv_output(&input_rows, false, false, true),
        ),
    ];

    let prompt = format!(
        r#"Normalize the CSV below into deterministic JSON.

Input CSV:
```csv
{csv}
```

Rules:
1. The header is exactly id,name,signup_date,score,notes. Data rows contain no embedded commas or quotes.
2. Normalize signup_date from YYYY/MM/DD, DD-MM-YYYY, or YYYY-MM-DD into YYYY-MM-DD.
3. Empty cells must be preserved as JSON null (never as "" and never omitted). Each output row has exactly the keys id, name, signup_date, score, notes. score is an integer or null.
4. Deduplicate rows by id, keeping the first occurrence in input order. Record each dropped duplicate id in encounter order in duplicate_ids and set dropped_count to the number of dropped rows.
5. Preserve stable first-seen input order in rows.

Return only a JSON object with keys rows, duplicate_ids, dropped_count."#,
        csv = csv
    );
    let starter = "# starter\ndef normalize_csv(csv_text):\n    return {\"rows\": [], \"duplicate_ids\": [], \"dropped_count\": 0}\n".to_string();

    Ok(make_instance(
        spec,
        seed,
        difficulty,
        "Normalize mixed-format CSV rows".to_string(),
        prompt,
        Some(starter),
        vec![
            "Return only valid JSON".to_string(),
            "Preserve missing fields as null".to_string(),
            "Deduplicate by id keeping first occurrence".to_string(),
        ],
        expected,
        mutants,
    ))
}

fn build_csv_output(
    rows: &[CsvRow],
    keep_last: bool,
    missing_as_empty: bool,
    raw_dates: bool,
) -> Value {
    let mut last_index: BTreeMap<&str, usize> = BTreeMap::new();
    if keep_last {
        for (idx, row) in rows.iter().enumerate() {
            last_index.insert(row.id.as_str(), idx);
        }
    }
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    let mut output_rows: Vec<Value> = Vec::new();
    let mut duplicate_ids: Vec<String> = Vec::new();
    let mut dropped = 0usize;
    for (idx, row) in rows.iter().enumerate() {
        if keep_last {
            if last_index.get(row.id.as_str()).copied() != Some(idx) {
                duplicate_ids.push(row.id.clone());
                dropped += 1;
                continue;
            }
        } else if !seen.insert(row.id.as_str()) {
            duplicate_ids.push(row.id.clone());
            dropped += 1;
            continue;
        }
        let date_value = if raw_dates {
            row.date_input.clone()
        } else {
            row.date_iso.clone()
        };
        let name_value = match &row.name {
            Some(s) => Value::String(s.clone()),
            None if missing_as_empty => Value::String(String::new()),
            None => Value::Null,
        };
        let score_value = match row.score {
            Some(n) => json!(n),
            None if missing_as_empty => Value::String(String::new()),
            None => Value::Null,
        };
        let notes_value = match &row.notes {
            Some(s) => Value::String(s.clone()),
            None if missing_as_empty => Value::String(String::new()),
            None => Value::Null,
        };
        output_rows.push(json!({
            "id": row.id.clone(),
            "name": name_value,
            "signup_date": date_value,
            "score": score_value,
            "notes": notes_value,
        }));
    }
    json!({
        "rows": output_rows,
        "duplicate_ids": duplicate_ids,
        "dropped_count": dropped,
    })
}

fn normalize_model_field(record: &Value) -> String {
    match record.get("model") {
        Some(Value::String(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("unknown") {
                "unknown".to_string()
            } else {
                trimmed.to_string()
            }
        }
        _ => "unknown".to_string(),
    }
}

#[derive(Debug, Clone, Default)]
struct TokenAgg {
    turns: i64,
    input_tokens: i64,
    cache_read_tokens: i64,
    output_tokens: i64,
}

fn build_nested_json_rollup(
    seed: u64,
    difficulty: &str,
    params: Option<&TemplateStressParams>,
) -> Result<TemplateInstance> {
    let spec = template_spec(TEMPLATE_NESTED_JSON_ROLLUP)
        .ok_or_else(|| anyhow!("missing template spec"))?;
    let mut rng = SeededRng::new(derive_seed(
        &[TEMPLATE_NESTED_JSON_ROLLUP, difficulty],
        seed,
    ));
    let diff_idx = difficulty_index(difficulty);
    let days_count = if diff_idx >= 2 { 3usize } else { 2usize };
    let base_events = 6 + diff_idx * 2; // 6, 8, 10
    let base_date = safe_date(
        2026,
        1 + rng.next_range(6) as u32,
        1 + rng.next_range(10) as u32,
    );
    let models = ["alpha-mini", "beta-pro", "gamma-lite"];
    let id_prefix = format!("evt{}", 100 + rng.next_range(800));

    let mut records: Vec<Value> = Vec::new();
    for i in 0..base_events {
        let (date, hour, minute) = if i == 0 {
            (base_date, 23u32, 45u32)
        } else if i == 1 {
            (base_date + ChronoDuration::days(1), 0u32, 15u32)
        } else if i == 6 && days_count >= 3 {
            (
                base_date + ChronoDuration::days(2),
                12u32,
                rng.next_range(50) as u32,
            )
        } else {
            let day_off = rng.next_range(days_count);
            (
                base_date + ChronoDuration::days(day_off as i64),
                rng.next_range(24) as u32,
                rng.next_range(60) as u32,
            )
        };
        let timestamp = format!("{}T{:02}:{:02}:00Z", date, hour, minute);
        let event_id = format!("{}-{:02}", id_prefix, i);
        let mut record = Map::new();
        record.insert("event_id".to_string(), Value::String(event_id));
        record.insert("timestamp".to_string(), Value::String(timestamp));
        if i == 2 {
            record.insert("model".to_string(), Value::String(String::new()));
        } else if i == 3 {
            record.insert("model".to_string(), Value::Null);
        } else if i == 4 {
            record.insert("model".to_string(), Value::String("unknown".to_string()));
        } else if i == 5 {
            record.insert("model".to_string(), Value::String(models[2].to_string()));
        } else if i == 6 && diff_idx >= 2 {
            // Intentionally omit the model key for the hard variant.
        } else {
            record.insert(
                "model".to_string(),
                Value::String(models[i % 2].to_string()),
            );
        }
        let (input, cache, output) = if i == 5 {
            (0i64, 0i64, 0i64)
        } else {
            let input = 80 + rng.next_range(420) as i64;
            let cache = 5 + rng.next_range((input / 3 + 1) as usize) as i64;
            let output = 5 + rng.next_range(80) as i64;
            (input, cache, output)
        };
        record.insert("input_tokens".to_string(), json!(input));
        record.insert("cache_read_tokens".to_string(), json!(cache));
        record.insert("output_tokens".to_string(), json!(output));
        records.push(Value::Object(record));
    }

    if params.map(|p| p.missing_field_boost).unwrap_or(false) {
        let extra_missing = 2 + diff_idx;
        for m in 0..extra_missing {
            let day_off = rng.next_range(days_count);
            let date = base_date + ChronoDuration::days(day_off as i64);
            let timestamp = format!(
                "{}T{:02}:{:02}:{:02}Z",
                date,
                rng.next_range(24) as u32,
                rng.next_range(60) as u32,
                rng.next_range(60) as u32
            );
            let mut record = Map::new();
            record.insert(
                "event_id".to_string(),
                Value::String(format!("{}-m{:02}", id_prefix, m)),
            );
            record.insert("timestamp".to_string(), Value::String(timestamp));
            match m % 4 {
                0 => {
                    // Model key and all token fields are intentionally absent.
                }
                1 => {
                    record.insert("model".to_string(), Value::Null);
                    record.insert(
                        "input_tokens".to_string(),
                        json!(120 + rng.next_range(60) as i64),
                    );
                    record.insert("cache_read_tokens".to_string(), Value::Null);
                    record.insert("output_tokens".to_string(), json!(0));
                }
                2 => {
                    record.insert("model".to_string(), Value::String("   ".to_string()));
                    record.insert("input_tokens".to_string(), json!(0));
                    record.insert(
                        "output_tokens".to_string(),
                        json!(12 + rng.next_range(40) as i64),
                    );
                }
                _ => {
                    record.insert(
                        "model".to_string(),
                        Value::String(models[m % models.len()].to_string()),
                    );
                    record.insert(
                        "input_tokens".to_string(),
                        json!(60 + rng.next_range(80) as i64),
                    );
                    record.insert("cache_read_tokens".to_string(), json!(0));
                }
            }
            records.push(Value::Object(record));
        }
    }

    let dup_source = records
        .get(1)
        .cloned()
        .unwrap_or_else(|| records[0].clone());
    let mut dup_map = Map::new();
    dup_map.insert(
        "event_id".to_string(),
        Value::String(value_str(&dup_source, "event_id")),
    );
    dup_map.insert(
        "timestamp".to_string(),
        Value::String(value_str(&dup_source, "timestamp")),
    );
    dup_map.insert(
        "model".to_string(),
        dup_source.get("model").cloned().unwrap_or(Value::Null),
    );
    dup_map.insert(
        "input_tokens".to_string(),
        json!(value_i64(&dup_source, "input_tokens") + 333),
    );
    dup_map.insert(
        "cache_read_tokens".to_string(),
        json!(value_i64(&dup_source, "cache_read_tokens") + 17),
    );
    dup_map.insert(
        "output_tokens".to_string(),
        json!(value_i64(&dup_source, "output_tokens") + 11),
    );
    records.push(Value::Object(dup_map));

    if params.map(|p| p.duplicate_boost).unwrap_or(false) {
        let extra_dups = 2 + diff_idx;
        let pool_len = records.len();
        for _ in 0..extra_dups {
            let source_idx = rng.next_range(pool_len);
            let source = records[source_idx].clone();
            let mut dup_map = source.as_object().cloned().unwrap_or_default();
            dup_map.insert(
                "input_tokens".to_string(),
                json!(value_i64(&source, "input_tokens") + 100 + rng.next_range(50) as i64),
            );
            dup_map.insert(
                "cache_read_tokens".to_string(),
                json!(value_i64(&source, "cache_read_tokens") + 3),
            );
            dup_map.insert(
                "output_tokens".to_string(),
                json!(value_i64(&source, "output_tokens") + 5),
            );
            records.push(Value::Object(dup_map));
        }
    }

    if has_edge_case(params, "missing_timestamp") {
        let mut record = Map::new();
        record.insert(
            "event_id".to_string(),
            Value::String(format!("{}-mt", id_prefix)),
        );
        record.insert("model".to_string(), Value::String("unknown".to_string()));
        record.insert(
            "input_tokens".to_string(),
            json!(42 + rng.next_range(40) as i64),
        );
        record.insert("cache_read_tokens".to_string(), json!(3));
        record.insert("output_tokens".to_string(), json!(7));
        records.push(Value::Object(record));
    }
    if has_edge_case(params, "missing_model_key") {
        let mut record = Map::new();
        record.insert(
            "event_id".to_string(),
            Value::String(format!("{}-mm", id_prefix)),
        );
        record.insert(
            "timestamp".to_string(),
            Value::String(format!("{}T08:30:00Z", base_date)),
        );
        record.insert(
            "input_tokens".to_string(),
            json!(70 + rng.next_range(30) as i64),
        );
        record.insert("cache_read_tokens".to_string(), json!(0));
        record.insert("output_tokens".to_string(), json!(9));
        records.push(Value::Object(record));
    }
    if has_edge_case(params, "null_field_value") {
        let mut record = Map::new();
        record.insert(
            "event_id".to_string(),
            Value::String(format!("{}-nf", id_prefix)),
        );
        record.insert(
            "timestamp".to_string(),
            Value::String(format!("{}T09:15:00Z", base_date)),
        );
        record.insert("model".to_string(), Value::Null);
        record.insert("input_tokens".to_string(), Value::Null);
        record.insert("cache_read_tokens".to_string(), Value::Null);
        record.insert("output_tokens".to_string(), json!(0));
        records.push(Value::Object(record));
    }
    if has_edge_case(params, "duplicate_key") || has_edge_case(params, "duplicate_event_id") {
        let source = records.first().cloned().unwrap_or_else(|| json!({}));
        let mut dup_map = source.as_object().cloned().unwrap_or_default();
        dup_map.insert(
            "input_tokens".to_string(),
            json!(value_i64(&source, "input_tokens") + 9),
        );
        records.push(Value::Object(dup_map));
    }

    let input_json = serde_json::to_string_pretty(&Value::Array(records.clone()))?;
    let expected = build_rollup_output(&records, false, false, false);
    let mutants = vec![
        mutant_from_value(
            "double_count_cache_tokens",
            &build_rollup_output(&records, true, false, false),
        ),
        mutant_from_value(
            "drop_zero_token_turns",
            &build_rollup_output(&records, false, true, false),
        ),
        mutant_from_value(
            "keep_duplicate_events",
            &build_rollup_output(&records, false, false, true),
        ),
    ];

    let prompt = format!(
        r#"Roll up the UTC token events below into deterministic JSON.

Input events JSON:
```json
{input_json}
```

Rules:
1. Timestamps are UTC ISO-8601 of the form YYYY-MM-DDTHH:MM:SSZ. Group by UTC calendar date (the first 10 characters).
2. Remove duplicate event_id values, keeping the first occurrence in input order. Record each removed duplicate event_id in encounter order in duplicate_event_ids.
3. Normalize model names by trimming whitespace. Empty strings, null, missing model keys, and case-insensitive "unknown" are all grouped under the model name "unknown". Other names are kept as trimmed.
4. input_tokens already includes cache_read_tokens. Never add cache_read_tokens into input_tokens; report input_tokens and cache_read_tokens separately.
5. Every deduplicated event counts as one turn in its date/model bucket, even when input_tokens, cache_read_tokens, and output_tokens are all zero.
6. Sort days ascending by date and models ascending by model name. totals sums turns, input_tokens, cache_read_tokens, and output_tokens across that day's models.

Return only a JSON object with keys days and duplicate_event_ids. Each day has keys date, models, totals. Each model entry has keys model, turns, input_tokens, cache_read_tokens, output_tokens. totals has keys turns, input_tokens, cache_read_tokens, output_tokens."#,
        input_json = input_json
    );
    let starter =
        "# starter\ndef rollup(events):\n    return {\"days\": [], \"duplicate_event_ids\": []}\n"
            .to_string();

    Ok(make_instance(
        spec,
        seed,
        difficulty,
        "Roll up multi-day UTC token events".to_string(),
        prompt,
        Some(starter),
        vec![
            "Return only valid JSON".to_string(),
            "Do not double count cache tokens".to_string(),
            "Keep zero-token turns".to_string(),
        ],
        expected,
        mutants,
    ))
}

fn build_rollup_output(
    records: &[Value],
    double_count_cache: bool,
    drop_zero_turns: bool,
    keep_duplicates: bool,
) -> Value {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut duplicate_ids: Vec<String> = Vec::new();
    let mut by_day: BTreeMap<String, BTreeMap<String, TokenAgg>> = BTreeMap::new();
    for record in records {
        let event_id = value_str(record, "event_id");
        if !keep_duplicates && !seen.insert(event_id.clone()) {
            duplicate_ids.push(event_id);
            continue;
        }
        let timestamp = value_str(record, "timestamp");
        let date: String = timestamp.chars().take(10).collect();
        let model = normalize_model_field(record);
        let input = value_i64(record, "input_tokens");
        let cache = value_i64(record, "cache_read_tokens");
        let output = value_i64(record, "output_tokens");
        if drop_zero_turns && input + cache + output == 0 {
            continue;
        }
        let agg = by_day.entry(date).or_default().entry(model).or_default();
        agg.turns += 1;
        agg.input_tokens += input + if double_count_cache { cache } else { 0 };
        agg.cache_read_tokens += cache;
        agg.output_tokens += output;
    }

    let mut days: Vec<Value> = Vec::new();
    for (date, model_map) in by_day {
        let mut models_out: Vec<Value> = Vec::new();
        let mut totals = TokenAgg::default();
        for (model, agg) in model_map {
            totals.turns += agg.turns;
            totals.input_tokens += agg.input_tokens;
            totals.cache_read_tokens += agg.cache_read_tokens;
            totals.output_tokens += agg.output_tokens;
            models_out.push(json!({
                "model": model,
                "turns": agg.turns,
                "input_tokens": agg.input_tokens,
                "cache_read_tokens": agg.cache_read_tokens,
                "output_tokens": agg.output_tokens,
            }));
        }
        days.push(json!({
            "date": date,
            "models": models_out,
            "totals": {
                "turns": totals.turns,
                "input_tokens": totals.input_tokens,
                "cache_read_tokens": totals.cache_read_tokens,
                "output_tokens": totals.output_tokens,
            }
        }));
    }
    json!({
        "days": days,
        "duplicate_event_ids": duplicate_ids,
    })
}

// ---------------------------------------------------------------------------
// Family 2: Logic Implementation
// ---------------------------------------------------------------------------

fn build_utc_range_window(
    seed: u64,
    difficulty: &str,
    params: Option<&TemplateStressParams>,
) -> Result<TemplateInstance> {
    let spec =
        template_spec(TEMPLATE_UTC_RANGE_WINDOW).ok_or_else(|| anyhow!("missing template spec"))?;
    let mut rng = SeededRng::new(derive_seed(&[TEMPLATE_UTC_RANGE_WINDOW, difficulty], seed));
    let diff_idx = difficulty_index(difficulty);
    let span_days = 3 + diff_idx; // 3, 4, 5
    let base_date = safe_date(
        2026,
        1 + rng.next_range(9) as u32,
        1 + rng.next_range(15) as u32,
    );
    let end_date = base_date + ChronoDuration::days((span_days - 1) as i64);
    let empty_from = base_date + ChronoDuration::days(40);
    let empty_to = empty_from + ChronoDuration::days(1);
    let id_prefix = format!("rec{}", 100 + rng.next_range(800));

    let mut timestamp_specs: Vec<(NaiveDate, u32, u32, u32)> = vec![
        (base_date, 0, 0, 0),
        (base_date, 12, 30, 0),
        (end_date, 0, 0, 0),
        (end_date, 8, 0, 0),
        (end_date, 23, 59, 59),
        (base_date - ChronoDuration::days(1), 23, 59, 59),
        (end_date + ChronoDuration::days(1), 0, 0, 0),
    ];
    if span_days >= 4 {
        timestamp_specs.push((base_date + ChronoDuration::days(2), 9, 15, 0));
    }
    if params.map(|p| p.boundary_boost).unwrap_or(false) {
        timestamp_specs.extend([
            (base_date, 0, 0, 0),
            (base_date, 0, 0, 1),
            (base_date - ChronoDuration::days(1), 23, 59, 59),
            (end_date, 23, 59, 59),
            (end_date, 23, 59, 58),
            (end_date + ChronoDuration::days(1), 0, 0, 0),
        ]);
    }
    if has_edge_case(params, "session_crosses_midnight") {
        timestamp_specs.extend([
            (base_date, 0, 0, 1),
            (base_date - ChronoDuration::days(1), 23, 59, 59),
        ]);
    }
    if has_edge_case(params, "inclusive_window_boundary")
        || has_edge_case(params, "exclusive_window_boundary")
    {
        timestamp_specs.extend([(base_date, 0, 0, 0), (end_date, 23, 59, 59)]);
    }
    if has_edge_case(params, "timezone_boundary") {
        timestamp_specs.extend([
            (base_date, 23, 59, 59),
            (end_date + ChronoDuration::days(1), 0, 0, 0),
        ]);
    }

    let mut records: Vec<Value> = Vec::new();
    for (idx, (date, hour, minute, second)) in timestamp_specs.into_iter().enumerate() {
        let timestamp = format!("{}T{:02}:{:02}:{:02}Z", date, hour, minute, second);
        let amount = 10 + rng.next_range(190) as i64;
        records.push(json!({
            "id": format!("{}-{:02}", id_prefix, idx),
            "timestamp": timestamp,
            "amount": amount,
        }));
    }
    if has_edge_case(params, "missing_timestamp") {
        records.push(json!({
            "id": format!("{}-mt", id_prefix),
            "amount": 55,
        }));
    }
    rng.shuffle(&mut records);

    let input = json!({
        "queries": [
            {"label": "main", "from": base_date.to_string(), "to": end_date.to_string()},
            {"label": "empty", "from": empty_from.to_string(), "to": empty_to.to_string()},
        ],
        "records": records,
    });
    let input_json = serde_json::to_string_pretty(&input)?;
    let expected = build_window_output(&input, false, false, false);
    let mutants = vec![
        mutant_from_value(
            "exclusive_start_midnight",
            &build_window_output(&input, true, false, false),
        ),
        mutant_from_value(
            "exclusive_end_day",
            &build_window_output(&input, false, true, false),
        ),
        mutant_from_value(
            "null_empty_window_totals",
            &build_window_output(&input, false, false, true),
        ),
    ];

    let prompt = format!(
        r#"Compute inclusive UTC date-range window aggregates for the queries below.

Input JSON:
```json
{input_json}
```

Rules:
1. Each query has from and to dates in YYYY-MM-DD. The window is inclusive of both from and to in UTC.
2. A record is included when the first 10 characters of its timestamp (its UTC date) satisfy from <= date <= to. Records may appear out of order in the input. Bucket any record with a missing or empty timestamp under the empty string key "".
3. For every query, by_day must contain one entry for every inclusive calendar day from from through to, in ascending date order, including days with zero matching records. Each by_day entry has keys date, count, total_amount.
4. Empty windows are zero-safe: count is 0, total_amount is 0, included_ids is [], and by_day still lists every day in the window with count 0 and total_amount 0.
5. included_ids lists matching record ids sorted by timestamp ascending, then id ascending.
6. Each result has keys label, from, to, days (inclusive day count), count, total_amount, by_day, included_ids. Results follow the input query order.

Return only a JSON object with the key results."#,
        input_json = input_json
    );
    let starter =
        "# starter\ndef window_aggregate(data):\n    return {\"results\": []}\n".to_string();

    Ok(make_instance(
        spec,
        seed,
        difficulty,
        "Aggregate inclusive UTC date windows".to_string(),
        prompt,
        Some(starter),
        vec![
            "Return only valid JSON".to_string(),
            "Bounds are inclusive in UTC".to_string(),
            "Zero-fill empty windows".to_string(),
        ],
        expected,
        mutants,
    ))
}

fn build_window_output(
    input: &Value,
    exclude_start_midnight: bool,
    exclude_end_day: bool,
    empty_as_null: bool,
) -> Value {
    let queries = input
        .get("queries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let records = input
        .get("records")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut results: Vec<Value> = Vec::new();
    for query in &queries {
        let label = value_str(query, "label");
        let from = value_str(query, "from");
        let to = value_str(query, "to");
        let mut day_dates: Vec<String> = Vec::new();
        if let (Ok(start), Ok(end)) = (
            NaiveDate::parse_from_str(&from, "%Y-%m-%d"),
            NaiveDate::parse_from_str(&to, "%Y-%m-%d"),
        ) {
            if start <= end {
                let mut cur = start;
                while cur <= end {
                    day_dates.push(cur.to_string());
                    cur += ChronoDuration::days(1);
                }
            }
        }
        let mut day_stats: BTreeMap<String, (i64, i64)> = day_dates
            .iter()
            .map(|day| (day.clone(), (0i64, 0i64)))
            .collect();
        let mut included: Vec<(String, String)> = Vec::new();
        let start_midnight = format!("{from}T00:00:00Z");
        for record in &records {
            let timestamp = value_str(record, "timestamp");
            if timestamp.len() < 10 {
                continue;
            }
            let date = &timestamp[..10];
            if date < from.as_str() || date > to.as_str() {
                continue;
            }
            if exclude_start_midnight && timestamp == start_midnight {
                continue;
            }
            if exclude_end_day && date == to.as_str() {
                continue;
            }
            let amount = value_i64(record, "amount");
            if let Some(stat) = day_stats.get_mut(date) {
                stat.0 += 1;
                stat.1 += amount;
            }
            included.push((timestamp.clone(), value_str(record, "id")));
        }
        included.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        let included_ids: Vec<String> = included.into_iter().map(|(_, id)| id).collect();
        let count: i64 = day_stats.values().map(|stat| stat.0).sum();
        let total_amount: i64 = day_stats.values().map(|stat| stat.1).sum();
        let by_day: Vec<Value> = day_dates
            .iter()
            .map(|day| {
                let (day_count, day_amount) = day_stats.get(day).copied().unwrap_or((0, 0));
                json!({
                    "date": day,
                    "count": day_count,
                    "total_amount": day_amount,
                })
            })
            .collect();
        if empty_as_null && count == 0 {
            results.push(json!({
                "label": label,
                "from": from,
                "to": to,
                "days": day_dates.len(),
                "count": 0,
                "total_amount": Value::Null,
                "by_day": Vec::<Value>::new(),
                "included_ids": included_ids,
            }));
        } else {
            results.push(json!({
                "label": label,
                "from": from,
                "to": to,
                "days": day_dates.len(),
                "count": count,
                "total_amount": total_amount,
                "by_day": by_day,
                "included_ids": included_ids,
            }));
        }
    }
    json!({ "results": results })
}

#[derive(Debug, Clone)]
struct RankCandidate {
    id: String,
    samples: i64,
    passes: i64,
    total_cost_cents: i64,
    input_index: usize,
}

fn push_candidate(
    candidates: &mut Vec<RankCandidate>,
    prefix: &str,
    suffix: &str,
    samples: i64,
    passes: i64,
    total_cost_cents: i64,
) {
    let input_index = candidates.len();
    candidates.push(RankCandidate {
        id: format!("{prefix}-{suffix}"),
        samples,
        passes,
        total_cost_cents,
        input_index,
    });
}

fn build_rank_filter_tiebreak(seed: u64, difficulty: &str) -> Result<TemplateInstance> {
    let spec = template_spec(TEMPLATE_RANK_FILTER_TIEBREAK)
        .ok_or_else(|| anyhow!("missing template spec"))?;
    let mut rng = SeededRng::new(derive_seed(
        &[TEMPLATE_RANK_FILTER_TIEBREAK, difficulty],
        seed,
    ));
    let diff_idx = difficulty_index(difficulty);
    let min_samples = 4 + rng.next_range(4) as i64; // 4..7
    let prefix = format!("c{}", 10 + rng.next_range(80));

    let mut candidates: Vec<RankCandidate> = Vec::new();
    // Boundary sample count, pass_rate (m-1)/m, cost $1.20 per pass.
    let boundary_passes = min_samples - 1;
    push_candidate(
        &mut candidates,
        &prefix,
        "a",
        min_samples,
        boundary_passes,
        boundary_passes * 120,
    );
    // Same pass_rate as boundary, cheaper cost $0.90 per pass.
    let cost_tie_passes = boundary_passes * 2;
    push_candidate(
        &mut candidates,
        &prefix,
        "c",
        min_samples * 2,
        cost_tie_passes,
        cost_tie_passes * 90,
    );
    // Tie on both pass_rate and cost: input order is e before d, expected id asc is d before e.
    let tie_samples = min_samples * 2;
    let tie_passes = min_samples;
    push_candidate(
        &mut candidates,
        &prefix,
        "e",
        tie_samples,
        tie_passes,
        tie_passes * 50,
    );
    push_candidate(
        &mut candidates,
        &prefix,
        "d",
        tie_samples,
        tie_passes,
        tie_passes * 50,
    );
    // Zero-pass candidate: cost_per_pass must be null.
    push_candidate(&mut candidates, &prefix, "z", min_samples + 1, 0, 100);
    // Excluded by minimum-sample filter.
    push_candidate(
        &mut candidates,
        &prefix,
        "x",
        min_samples - 1,
        min_samples - 1,
        (min_samples - 1) * 10,
    );
    for extra in 0..diff_idx {
        let suffix = ["f", "g", "h"][extra % 3];
        let samples = min_samples + rng.next_range(5) as i64;
        let passes = rng.next_range((samples + 1) as usize) as i64;
        let total_cost_cents = 50 + rng.next_range(600) as i64;
        push_candidate(
            &mut candidates,
            &prefix,
            suffix,
            samples,
            passes,
            total_cost_cents,
        );
    }

    rng.shuffle(&mut candidates);
    // Keep the id-tiebreak pair in the input order e before d so an
    // input-order mutant differs from the required id-ascending order.
    let id_e = format!("{prefix}-e");
    let id_d = format!("{prefix}-d");
    let pos_e = candidates.iter().position(|c| c.id == id_e);
    let pos_d = candidates.iter().position(|c| c.id == id_d);
    if let (Some(pe), Some(pd)) = (pos_e, pos_d) {
        if pe > pd {
            candidates.swap(pe, pd);
        }
    }
    for (idx, candidate) in candidates.iter_mut().enumerate() {
        candidate.input_index = idx;
    }

    let candidates_json: Vec<Value> = candidates
        .iter()
        .map(|candidate| {
            json!({
                "id": candidate.id.clone(),
                "samples": candidate.samples,
                "passes": candidate.passes,
                "total_cost_cents": candidate.total_cost_cents,
            })
        })
        .collect();
    let input = json!({
        "min_samples": min_samples,
        "candidates": candidates_json,
    });
    let input_json = serde_json::to_string_pretty(&input)?;
    let expected = build_rank_output(&candidates, min_samples, false, false, false, false);
    let mutants = vec![
        mutant_from_value(
            "zero_denominator_zero_cost",
            &build_rank_output(&candidates, min_samples, false, true, false, false),
        ),
        mutant_from_value(
            "ignore_id_tiebreak",
            &build_rank_output(&candidates, min_samples, false, false, true, false),
        ),
        mutant_from_value(
            "strict_min_samples_filter",
            &build_rank_output(&candidates, min_samples, true, false, false, false),
        ),
        mutant_from_value(
            "ignore_cost_tiebreak",
            &build_rank_output(&candidates, min_samples, false, false, false, true),
        ),
    ];

    let prompt = format!(
        r#"Filter and rank candidates deterministically.

Input JSON:
```json
{input_json}
```

Rules:
1. Include only candidates with samples >= min_samples (inclusive). Sort excluded candidate ids ascending in excluded_ids.
2. pass_rate is passes / samples. Sorting and ranking must use unrounded exact numeric values (for example, compare exact rational ratios by cross-multiplication, never the rounded display strings).
3. cost_per_pass is (total_cost_cents / 100) / passes in USD. If passes == 0, cost_per_pass must be JSON null (never NaN, Infinity, or 0).
4. Rank included candidates using the unrounded exact values: pass_rate descending, then exact cost_per_pass ascending (null sorts after any numeric cost), then id ascending. Ranks are 1-based.
5. Only after sorting is complete, format pass_rate and cost_per_pass as strings with exactly 4 decimal places (for example "0.7500" or "1.0000"), rounded half-up to 4 decimals.
6. Each ranked entry has keys rank, id, samples, passes, pass_rate, cost_per_pass.

Return only a JSON object with keys ranked and excluded_ids."#,
        input_json = input_json
    );
    let starter = "# starter\ndef rank(data):\n    return {\"ranked\": [], \"excluded_ids\": []}\n"
        .to_string();

    Ok(make_instance(
        spec,
        seed,
        difficulty,
        "Filter and rank candidates with tie breaks".to_string(),
        prompt,
        Some(starter),
        vec![
            "Return only valid JSON".to_string(),
            "Use null for zero-denominator cost_per_pass".to_string(),
            "Apply deterministic multi-key ranking".to_string(),
        ],
        expected,
        mutants,
    ))
}

fn round_div_half_up(numerator: i128, denominator: i128) -> i64 {
    if denominator <= 0 {
        return 0;
    }
    ((2 * numerator + denominator) / (2 * denominator)) as i64
}

fn format_fixed_4(scaled: i64) -> String {
    format!("{}.{:04}", scaled / 10000, scaled % 10000)
}

fn format_ratio_4(num: i64, den: i64) -> String {
    if den <= 0 {
        return "0.0000".to_string();
    }
    let scaled = round_div_half_up(num as i128 * 10000, den as i128);
    format_fixed_4(scaled)
}

fn format_cost_per_pass_4(total_cost_cents: i64, passes: i64) -> Option<String> {
    if passes <= 0 {
        return None;
    }
    let scaled = round_div_half_up(total_cost_cents as i128 * 100, passes as i128);
    Some(format_fixed_4(scaled))
}

fn build_rank_output(
    candidates: &[RankCandidate],
    min_samples: i64,
    strict_filter: bool,
    zero_as_zero_cost: bool,
    ignore_id_tiebreak: bool,
    ignore_cost_tiebreak: bool,
) -> Value {
    let is_included = |c: &RankCandidate| {
        if strict_filter {
            c.samples > min_samples
        } else {
            c.samples >= min_samples
        }
    };
    let mut included: Vec<&RankCandidate> = candidates.iter().filter(|c| is_included(c)).collect();
    let mut excluded: Vec<String> = candidates
        .iter()
        .filter(|c| !is_included(c))
        .map(|c| c.id.clone())
        .collect();
    excluded.sort();
    included.sort_by(|a, b| {
        let lhs = a.passes * b.samples;
        let rhs = b.passes * a.samples;
        if lhs != rhs {
            return rhs.cmp(&lhs);
        }
        if !ignore_cost_tiebreak {
            match (a.passes > 0, b.passes > 0) {
                (true, false) => return std::cmp::Ordering::Less,
                (false, true) => return std::cmp::Ordering::Greater,
                (true, true) => {
                    let cost_a = a.total_cost_cents * b.passes;
                    let cost_b = b.total_cost_cents * a.passes;
                    if cost_a != cost_b {
                        return cost_a.cmp(&cost_b);
                    }
                }
                (false, false) => {}
            }
        }
        if !ignore_id_tiebreak {
            return a.id.cmp(&b.id);
        }
        a.input_index.cmp(&b.input_index)
    });
    let ranked: Vec<Value> = included
        .iter()
        .enumerate()
        .map(|(rank_idx, candidate)| {
            let pass_rate = format_ratio_4(candidate.passes, candidate.samples);
            let cost = format_cost_per_pass_4(candidate.total_cost_cents, candidate.passes);
            let cost_value = match cost {
                Some(text) => Value::String(text),
                None if zero_as_zero_cost => Value::String("0.0000".to_string()),
                None => Value::Null,
            };
            json!({
                "rank": (rank_idx + 1) as i64,
                "id": candidate.id.clone(),
                "samples": candidate.samples,
                "passes": candidate.passes,
                "pass_rate": pass_rate,
                "cost_per_pass": cost_value,
            })
        })
        .collect();
    json!({
        "ranked": ranked,
        "excluded_ids": excluded,
    })
}

// ---------------------------------------------------------------------------
// Family 3: Debugging & Repair
// ---------------------------------------------------------------------------

fn is_falsy(value: &Value) -> bool {
    match value {
        Value::Bool(flag) => !*flag,
        Value::Number(number) => number.as_f64().map(|x| x == 0.0).unwrap_or(false),
        Value::String(text) => text.is_empty(),
        Value::Null => true,
        _ => false,
    }
}

fn resolve_config_value(
    raw: &Value,
    defaults: &Value,
    falsy_bug: bool,
    preserve_null: bool,
    omit_missing: bool,
) -> Value {
    let mut out = Map::new();
    if let Some(default_map) = defaults.as_object() {
        for (key, default_value) in default_map {
            let raw_entry = raw.get(key);
            let value = match raw_entry {
                None => {
                    if omit_missing {
                        continue;
                    }
                    default_value.clone()
                }
                Some(Value::Null) => {
                    if omit_missing {
                        out.insert(key.clone(), Value::Null);
                        continue;
                    }
                    if preserve_null {
                        Value::Null
                    } else {
                        default_value.clone()
                    }
                }
                Some(value) => {
                    if falsy_bug && is_falsy(value) {
                        default_value.clone()
                    } else {
                        value.clone()
                    }
                }
            };
            out.insert(key.clone(), value);
        }
    }
    Value::Object(out)
}

fn build_config_fallback_output(
    input: &Value,
    falsy_bug: bool,
    preserve_null: bool,
    omit_missing: bool,
) -> Value {
    let defaults = input.get("defaults").cloned().unwrap_or_else(|| json!({}));
    let cases = input
        .get("cases")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut out_cases: Vec<Value> = Vec::new();
    for case in &cases {
        let name = value_str(case, "name");
        let raw = case.get("raw").cloned().unwrap_or_else(|| json!({}));
        let resolved =
            resolve_config_value(&raw, &defaults, falsy_bug, preserve_null, omit_missing);
        out_cases.push(json!({
            "name": name,
            "resolved": resolved,
        }));
    }
    json!({ "cases": out_cases })
}

fn build_buggy_config_fallback(
    seed: u64,
    difficulty: &str,
    params: Option<&TemplateStressParams>,
) -> Result<TemplateInstance> {
    let spec = template_spec(TEMPLATE_BUGGY_CONFIG_FALLBACK)
        .ok_or_else(|| anyhow!("missing template spec"))?;
    let mut rng = SeededRng::new(derive_seed(
        &[TEMPLATE_BUGGY_CONFIG_FALLBACK, difficulty],
        seed,
    ));
    let timeout_default = [3000i64, 5000, 15000][rng.next_range(3)];
    let cache_default = rng.next_range(2) == 0;
    let label_default = ["default", "standard", "base"][rng.next_range(3)].to_string();
    let retries_default = 2 + rng.next_range(2) as i64;
    let mode_default = ["strict", "balanced"][rng.next_range(2)].to_string();
    let other_mode = if mode_default == "strict" {
        "balanced"
    } else {
        "strict"
    };
    let defaults = json!({
        "timeout_ms": timeout_default,
        "enable_cache": cache_default,
        "label": label_default,
        "retries": retries_default,
        "mode": mode_default,
    });
    let custom_label = format!("custom-{}", ["alpha", "beta", "gamma"][rng.next_range(3)]);
    let custom_timeout = [250i64, 750, 1250][rng.next_range(3)];

    let mut cases: Vec<(String, Value)> = vec![
        (
            "all_falsy".to_string(),
            json!({"timeout_ms": 0, "enable_cache": false, "label": "", "retries": null}),
        ),
        (
            "nulls_override_nothing".to_string(),
            json!({"timeout_ms": null, "enable_cache": null, "label": null, "retries": null, "mode": null}),
        ),
        ("omitted_keys".to_string(), json!({})),
        (
            "mixed_overrides".to_string(),
            json!({
                "timeout_ms": custom_timeout,
                "enable_cache": !cache_default,
                "label": custom_label,
                "retries": 0,
                "mode": other_mode,
            }),
        ),
        (
            "zero_and_false_only".to_string(),
            json!({"retries": 0, "enable_cache": false, "label": ""}),
        ),
        ("null_mode_only".to_string(), json!({"mode": null})),
    ];
    if params.map(|p| p.falsy_boost).unwrap_or(false) {
        cases.extend([
            ("falsy_timeout_zero".to_string(), json!({"timeout_ms": 0})),
            (
                "falsy_cache_false".to_string(),
                json!({"enable_cache": false}),
            ),
            ("falsy_label_empty".to_string(), json!({"label": ""})),
            ("falsy_retries_zero".to_string(), json!({"retries": 0})),
            ("falsy_mode_empty".to_string(), json!({"mode": ""})),
            (
                "falsy_mixed_with_null".to_string(),
                json!({
                    "timeout_ms": 0,
                    "enable_cache": false,
                    "label": "",
                    "retries": null,
                    "mode": "",
                }),
            ),
        ]);
    }
    if has_edge_case(params, "empty_string_override") {
        cases.push((
            "edge_empty_string_override".to_string(),
            json!({"label": ""}),
        ));
    }
    if has_edge_case(params, "zero_value_override") {
        cases.push((
            "edge_zero_value_override".to_string(),
            json!({"timeout_ms": 0, "retries": 0, "enable_cache": false}),
        ));
    }
    if has_edge_case(params, "null_fallback_only") {
        cases.push((
            "edge_null_fallback_only".to_string(),
            json!({"timeout_ms": null, "label": null}),
        ));
    }
    rng.shuffle(&mut cases);

    let cases_json: Vec<Value> = cases
        .iter()
        .map(|(name, raw)| json!({"name": name, "raw": raw}))
        .collect();
    let input = json!({
        "defaults": defaults,
        "cases": cases_json,
    });
    let input_json = serde_json::to_string_pretty(&input)?;
    let expected = build_config_fallback_output(&input, false, false, false);
    let mutants = vec![
        mutant_from_value(
            "falsy_truthiness_bug",
            &build_config_fallback_output(&input, true, false, false),
        ),
        mutant_from_value(
            "preserve_null_instead_of_default",
            &build_config_fallback_output(&input, false, true, false),
        ),
        mutant_from_value(
            "omit_defaulted_keys",
            &build_config_fallback_output(&input, false, false, true),
        ),
    ];

    let defective_code = r#"def resolve_config(raw, defaults):
    resolved = dict(defaults)
    for key, value in raw.items():
        if value:
            resolved[key] = value
    return resolved
"#;
    let prompt = format!(
        r#"The config resolver below does not satisfy its requirements. Repair its semantics and compute the exact resolved output table for every input case.

Current code:
```python
{code}
```

Input JSON:
```json
{input_json}
```

Rules:
1. For every key in defaults, resolve that key from raw.
2. A raw value of 0, false, or "" is a present value and must be preserved exactly.
3. Only a null value or an omitted key falls back to the default value.
4. Output cases must follow the input cases order. Each case has keys name and resolved. resolved has exactly the keys from defaults.

Return only a JSON object with the key cases."#,
        code = defective_code,
        input_json = input_json
    );
    let starter = defective_code.to_string();

    Ok(make_instance(
        spec,
        seed,
        difficulty,
        "Repair falsy config fallback semantics".to_string(),
        prompt,
        Some(starter),
        vec![
            "Return only valid JSON".to_string(),
            "Preserve 0, false, and empty string".to_string(),
            "Fallback only for null or omitted keys".to_string(),
        ],
        expected,
        mutants,
    ))
}

#[derive(Debug, Clone)]
struct StateEvent {
    event_id: String,
    kind: String,
    actor: String,
    content: Option<String>,
}

fn make_state_event(
    prefix: &str,
    counter: &mut usize,
    kind: &str,
    actor: &str,
    content: Option<String>,
) -> StateEvent {
    let id = format!("{}-{:02}", prefix, *counter);
    *counter += 1;
    StateEvent {
        event_id: id,
        kind: kind.to_string(),
        actor: actor.to_string(),
        content,
    }
}

fn build_state_machine_output(
    input: &Value,
    author_verify_bypass: bool,
    stale_edit_keeps_verified: bool,
    no_idempotency_guard: bool,
) -> Value {
    let initial = input.get("initial").cloned().unwrap_or_else(|| json!({}));
    let mut state = value_str(&initial, "state");
    if state.is_empty() {
        state = "draft".to_string();
    }
    let mut version = initial.get("version").and_then(Value::as_i64).unwrap_or(1);
    let mut verified_version: Option<i64> = initial.get("verified_version").and_then(Value::as_i64);
    let events = input
        .get("events")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut applied: Vec<String> = Vec::new();
    let mut rejections: Vec<Value> = Vec::new();

    for event in &events {
        let event_id = value_str(event, "event_id");
        let kind = value_str(event, "type");
        let actor = value_str(event, "actor");
        if !no_idempotency_guard {
            if seen.contains(&event_id) {
                rejections.push(json!({"event_id": event_id, "reason": "duplicate_event"}));
                continue;
            }
            seen.insert(event_id.clone());
        }
        match kind.as_str() {
            "edit" => {
                version += 1;
                if stale_edit_keeps_verified && state == "verified" {
                    // Mutant behavior: keep prior verification after edit.
                } else {
                    state = "draft".to_string();
                    verified_version = None;
                }
                applied.push(event_id);
            }
            "submit" => {
                if state == "draft" || state == "rejected" {
                    state = "pending".to_string();
                    applied.push(event_id);
                } else {
                    rejections.push(json!({"event_id": event_id, "reason": "invalid_transition"}));
                }
            }
            "verify" => {
                if state != "pending" {
                    rejections.push(json!({"event_id": event_id, "reason": "invalid_transition"}));
                } else if actor != "reviewer" && !author_verify_bypass {
                    rejections.push(json!({"event_id": event_id, "reason": "forbidden_actor"}));
                } else {
                    state = "verified".to_string();
                    verified_version = Some(version);
                    applied.push(event_id);
                }
            }
            "reject" => {
                if state != "pending" {
                    rejections.push(json!({"event_id": event_id, "reason": "invalid_transition"}));
                } else if actor != "reviewer" {
                    rejections.push(json!({"event_id": event_id, "reason": "forbidden_actor"}));
                } else {
                    state = "rejected".to_string();
                    verified_version = None;
                    applied.push(event_id);
                }
            }
            _ => {
                rejections.push(json!({"event_id": event_id, "reason": "unknown_event"}));
            }
        }
    }

    json!({
        "final_state": state,
        "final_version": version,
        "verified_version": verified_version,
        "applied_event_ids": applied,
        "rejections": rejections,
    })
}

fn build_buggy_state_machine(seed: u64, difficulty: &str) -> Result<TemplateInstance> {
    let spec = template_spec(TEMPLATE_BUGGY_STATE_MACHINE)
        .ok_or_else(|| anyhow!("missing template spec"))?;
    let mut rng = SeededRng::new(derive_seed(
        &[TEMPLATE_BUGGY_STATE_MACHINE, difficulty],
        seed,
    ));
    let diff_idx = difficulty_index(difficulty);
    let prefix = format!("ev{:04x}", (rng.next_u64() & 0xffff) as u16);
    let extra_edits = diff_idx + rng.next_range(2);
    let mut counter = 0usize;
    let mut events: Vec<StateEvent> = Vec::new();
    for i in 0..extra_edits {
        events.push(make_state_event(
            &prefix,
            &mut counter,
            "edit",
            "author",
            Some(format!("initial-edit-{}", i + 1)),
        ));
    }
    events.push(make_state_event(
        &prefix,
        &mut counter,
        "submit",
        "author",
        None,
    ));
    events.push(make_state_event(
        &prefix,
        &mut counter,
        "verify",
        "author",
        None,
    ));
    events.push(make_state_event(
        &prefix,
        &mut counter,
        "verify",
        "reviewer",
        None,
    ));
    let dup_edit = make_state_event(
        &prefix,
        &mut counter,
        "edit",
        "author",
        Some("post-verify-edit".to_string()),
    );
    events.push(dup_edit.clone());
    events.push(dup_edit);
    events.push(make_state_event(
        &prefix,
        &mut counter,
        "submit",
        "author",
        None,
    ));
    events.push(make_state_event(
        &prefix,
        &mut counter,
        "reject",
        "reviewer",
        None,
    ));
    events.push(make_state_event(
        &prefix,
        &mut counter,
        "submit",
        "author",
        None,
    ));
    events.push(make_state_event(
        &prefix,
        &mut counter,
        "verify",
        "reviewer",
        None,
    ));
    events.push(make_state_event(
        &prefix,
        &mut counter,
        "submit",
        "author",
        None,
    ));

    let events_json: Vec<Value> = events
        .iter()
        .map(|event| {
            let mut obj = Map::new();
            obj.insert("event_id".to_string(), json!(event.event_id.clone()));
            obj.insert("type".to_string(), json!(event.kind.clone()));
            obj.insert("actor".to_string(), json!(event.actor.clone()));
            if let Some(content) = &event.content {
                obj.insert("content".to_string(), json!(content.clone()));
            }
            Value::Object(obj)
        })
        .collect();
    let input = json!({
        "initial": {"state": "draft", "version": 1, "verified_version": null},
        "events": events_json,
    });
    let input_json = serde_json::to_string_pretty(&input)?;
    let expected = build_state_machine_output(&input, false, false, false);
    let mutants = vec![
        mutant_from_value(
            "allow_author_verify_bypass",
            &build_state_machine_output(&input, true, false, false),
        ),
        mutant_from_value(
            "stale_edit_keeps_verified",
            &build_state_machine_output(&input, false, true, false),
        ),
        mutant_from_value(
            "no_idempotency_guard",
            &build_state_machine_output(&input, false, false, true),
        ),
    ];

    let defective_code = r#"def apply_event(state, seen, event):
    kind = event["type"]
    if kind == "submit":
        if state["state"] in ("draft", "rejected"):
            state["state"] = "pending"
    elif kind == "verify":
        if state["state"] == "pending":
            state["state"] = "verified"
            state["verified_version"] = state["version"]
    elif kind == "reject":
        if state["state"] == "pending" and event["actor"] == "reviewer":
            state["state"] = "rejected"
            state["verified_version"] = None
    elif kind == "edit":
        state["version"] += 1
        if state["state"] != "verified":
            state["state"] = "draft"
            state["verified_version"] = None
"#;
    let prompt = format!(
        r#"The state machine below does not satisfy the rules. Trace the event sequence using the corrected rules and return the exact state JSON.

Current code:
```python
{code}
```

Input JSON:
```json
{input_json}
```

Correct rules:
1. Initial state is taken from initial. Track seen event_id values. If an event_id was already seen, skip the event and append {{"event_id": id, "reason": "duplicate_event"}} to rejections. This duplicate check applies to every event_id, including previously rejected events.
2. edit: always accepted. Increment version by 1. Set state to "draft" and verified_version to null (editing a verified, pending, or rejected record invalidates prior verification).
3. submit: accepted only when state is "draft" or "rejected", transitioning to "pending". Otherwise reject with reason "invalid_transition".
4. verify: accepted only when state is "pending" and actor is "reviewer", transitioning to "verified" and setting verified_version to the current version. If state is not "pending", reject with reason "invalid_transition". If state is "pending" but actor is not "reviewer", reject with reason "forbidden_actor".
5. reject: accepted only when state is "pending" and actor is "reviewer", transitioning to "rejected" and setting verified_version to null. Otherwise reject with reason "invalid_transition" when state is not "pending", or "forbidden_actor" when actor is not "reviewer".
6. applied_event_ids lists accepted event ids in application order. rejections lists rejection objects in encounter order.

Return only a JSON object with keys final_state, final_version, verified_version, applied_event_ids, rejections."#,
        code = defective_code,
        input_json = input_json
    );
    let starter = defective_code.to_string();

    Ok(make_instance(
        spec,
        seed,
        difficulty,
        "Trace repaired state machine transitions".to_string(),
        prompt,
        Some(starter),
        vec![
            "Return only valid JSON".to_string(),
            "Enforce idempotency and role guards".to_string(),
            "Invalidate verification on edit".to_string(),
        ],
        expected,
        mutants,
    ))
}

// ---------------------------------------------------------------------------
// Family 4: Repository Reasoning & Context Utilization
// ---------------------------------------------------------------------------

const AGENTS_MD: &str = r#"# AGENTS.md

## Invariants
- INV-UNKNOWN-BUCKET: Empty, null, or missing model names are grouped under "unknown".
- INV-INCLUSIVE-WINDOW: Date-range [from, to] bounds are inclusive in UTC.
- INV-NO-SILENT-FALLBACK: Config resolution falls back to defaults only for null or omitted keys.
- INV-CACHE-SUBSET: Cache token counts are a subset of input tokens and are never added twice.

## Rules
- Do not rename public functions.
- Keep changes minimal and deterministic.
"#;

const EXTRA_ARCH_DOC: &str = r#"# Architecture
Ingestion helpers are called by API and worker modules. Follow AGENTS.md invariants.
"#;

struct RepoScenario {
    root_cause_file: &'static str,
    symbol: &'static str,
    affected_callers: &'static [&'static str],
    fix_invariant: &'static str,
    wrong_invariant: &'static str,
    distractor_file: &'static str,
    distractor_symbol: &'static str,
    files: &'static [(&'static str, &'static str)],
}

const REPO_SCENARIOS: &[RepoScenario] = &[
    RepoScenario {
        root_cause_file: "src/rollup/rollup.py",
        symbol: "rollup_events",
        affected_callers: &[
            "src/api/reports.py:build_report",
            "src/workers/nightly.py:run_nightly",
        ],
        fix_invariant: "INV-UNKNOWN-BUCKET",
        wrong_invariant: "INV-INCLUSIVE-WINDOW",
        distractor_file: "src/rollup/helpers.py",
        distractor_symbol: "normalize_model",
        files: &[
            ("AGENTS.md", AGENTS_MD),
            (
                "src/rollup/rollup.py",
                r#"from src.rollup.helpers import normalize_model

def rollup_events(events):
    buckets = {}
    for event in events:
        model = normalize_model(event.get("model")) or "default"
        key = (event["timestamp"][:10], model)
        bucket = buckets.setdefault(key, {"turns": 0, "input_tokens": 0})
        bucket["turns"] += 1
        bucket["input_tokens"] += event.get("input_tokens", 0)
    return buckets
"#,
            ),
            (
                "src/rollup/helpers.py",
                r#"def normalize_model(value):
    if value is None:
        return ""
    return str(value).strip()
"#,
            ),
            (
                "src/api/reports.py",
                r#"from src.rollup.rollup import rollup_events

def build_report(events):
    return {"days": rollup_events(events)}
"#,
            ),
            (
                "src/workers/nightly.py",
                r#"from src.rollup.rollup import rollup_events

def run_nightly(events):
    return rollup_events(events)
"#,
            ),
            (
                "src/utils/time.py",
                r#"def utc_day(timestamp):
    return timestamp[:10]
"#,
            ),
            (
                "tests/test_rollup.py",
                r#"from src.rollup.rollup import rollup_events

def test_unknown_model_bucket():
    events = [{"event_id": "e1", "timestamp": "2026-01-01T00:05:00Z", "model": "", "input_tokens": 10}]
    result = rollup_events(events)
    assert ("2026-01-01", "unknown") in result
    assert ("2026-01-01", "default") not in result
"#,
            ),
        ],
    },
    RepoScenario {
        root_cause_file: "src/windows/range_filter.py",
        symbol: "filter_window",
        affected_callers: &[
            "src/api/export.py:export_window",
            "src/workers/scheduler.py:run_scheduled_export",
        ],
        fix_invariant: "INV-INCLUSIVE-WINDOW",
        wrong_invariant: "INV-NO-SILENT-FALLBACK",
        distractor_file: "src/utils/dates.py",
        distractor_symbol: "parse_utc",
        files: &[
            ("AGENTS.md", AGENTS_MD),
            (
                "src/windows/range_filter.py",
                r#"from src.utils.dates import parse_utc

def filter_window(records, start_date, end_date):
    start = parse_utc(start_date + "T00:00:00Z")
    end = parse_utc(end_date + "T00:00:00Z")
    return [r for r in records if start <= parse_utc(r["timestamp"]) < end]
"#,
            ),
            (
                "src/utils/dates.py",
                r#"from datetime import datetime, timezone

def parse_utc(text):
    return datetime.fromisoformat(text.replace("Z", "+00:00")).astimezone(timezone.utc)
"#,
            ),
            (
                "src/api/export.py",
                r#"from src.windows.range_filter import filter_window

def export_window(records, start_date, end_date):
    return {"records": filter_window(records, start_date, end_date)}
"#,
            ),
            (
                "src/workers/scheduler.py",
                r#"from src.windows.range_filter import filter_window

def run_scheduled_export(records, start_date, end_date):
    return filter_window(records, start_date, end_date)
"#,
            ),
            (
                "src/windows/formatting.py",
                r#"def format_window_label(start_date, end_date):
    return f"{start_date}..{end_date}"
"#,
            ),
            (
                "tests/test_window.py",
                r#"from src.windows.range_filter import filter_window

def test_end_day_is_inclusive():
    records = [{"id": "r1", "timestamp": "2026-02-03T23:59:59Z"}]
    result = filter_window(records, "2026-02-01", "2026-02-03")
    assert [r["id"] for r in result] == ["r1"]
"#,
            ),
        ],
    },
    RepoScenario {
        root_cause_file: "src/config/resolver.py",
        symbol: "resolve_config",
        affected_callers: &[
            "src/api/settings.py:get_settings",
            "src/workers/startup.py:load_worker_config",
        ],
        fix_invariant: "INV-NO-SILENT-FALLBACK",
        wrong_invariant: "INV-UNKNOWN-BUCKET",
        distractor_file: "src/utils/merge.py",
        distractor_symbol: "merge_non_null",
        files: &[
            ("AGENTS.md", AGENTS_MD),
            (
                "src/config/resolver.py",
                r#"from src.config.defaults import DEFAULT_CONFIG

def resolve_config(raw):
    resolved = dict(DEFAULT_CONFIG)
    for key, value in raw.items():
        if value:
            resolved[key] = value
    return resolved
"#,
            ),
            (
                "src/config/defaults.py",
                r#"DEFAULT_CONFIG = {
    "timeout_ms": 3000,
    "enable_cache": True,
    "label": "default",
}
"#,
            ),
            (
                "src/api/settings.py",
                r#"from src.config.resolver import resolve_config

def get_settings(raw):
    return resolve_config(raw)
"#,
            ),
            (
                "src/workers/startup.py",
                r#"from src.config.resolver import resolve_config

def load_worker_config(raw):
    return resolve_config(raw)
"#,
            ),
            (
                "src/utils/merge.py",
                r#"def merge_non_null(base, override):
    return {k: (override[k] if override.get(k) is not None else v) for k, v in base.items()}
"#,
            ),
            (
                "tests/test_resolver.py",
                r#"from src.config.resolver import resolve_config

def test_falsy_values_are_preserved():
    resolved = resolve_config({"timeout_ms": 0, "enable_cache": False, "label": ""})
    assert resolved == {"timeout_ms": 0, "enable_cache": False, "label": ""}
"#,
            ),
        ],
    },
];

fn build_mini_repo_localization(seed: u64, difficulty: &str) -> Result<TemplateInstance> {
    let spec = template_spec(TEMPLATE_MINI_REPO_LOCALIZATION)
        .ok_or_else(|| anyhow!("missing template spec"))?;
    let mut rng = SeededRng::new(derive_seed(
        &[TEMPLATE_MINI_REPO_LOCALIZATION, difficulty],
        seed,
    ));
    let scenario = &REPO_SCENARIOS[rng.next_range(REPO_SCENARIOS.len())];
    let mut files: Vec<(&'static str, &'static str)> = scenario.files.to_vec();
    if difficulty == "hard" {
        files.push(("docs/architecture.md", EXTRA_ARCH_DOC));
    }
    files.sort_by_key(|item| item.0);

    let mut prompt = String::new();
    prompt.push_str("You are inspecting a miniature repository. Identify the single root-cause file and symbol for the failing behavior described by the tests, list all affected callers, and name the AGENTS.md invariant the fix must preserve.\n\n");
    prompt.push_str("## Repository map\n");
    for (path, _) in &files {
        prompt.push_str(&format!("- {path}\n"));
    }
    prompt.push_str("\n## Failing behavior\nThe tests fail and expose a violation of one repository invariant. Locate the implementation responsible and every caller that invokes it.\n\n## File excerpts\n");
    for (path, content) in &files {
        prompt.push_str(&format!("\n### {path}\n```text\n{content}```\n"));
    }
    prompt.push_str("\nReturn only a JSON object with exactly these keys:\n");
    prompt.push_str("{\n  \"root_cause_file\": \"<repo-relative path>\",\n  \"symbol\": \"<function or constant name in root_cause_file>\",\n  \"affected_callers\": [\"<path>:<symbol>\"],\n  \"fix_invariant\": \"<INVARIANT-ID from AGENTS.md>\"\n}\n");
    prompt.push_str(
        "Sort affected_callers ascending and list only direct callers in the repository. Exclude test files (such as tests/... or *_test.*) when listing direct callers.\n",
    );

    let expected = json!({
        "root_cause_file": scenario.root_cause_file,
        "symbol": scenario.symbol,
        "affected_callers": scenario.affected_callers,
        "fix_invariant": scenario.fix_invariant,
    });
    let mut missing_caller = expected.clone();
    if let Some(arr) = missing_caller
        .get_mut("affected_callers")
        .and_then(Value::as_array_mut)
    {
        if arr.len() > 1 {
            arr.truncate(1);
        }
    }
    let mut wrong_invariant = expected.clone();
    if let Some(obj) = wrong_invariant.as_object_mut() {
        obj.insert("fix_invariant".to_string(), json!(scenario.wrong_invariant));
    }
    let mutants = vec![
        mutant_from_value(
            "pick_distractor_file",
            &json!({
                "root_cause_file": scenario.distractor_file,
                "symbol": scenario.distractor_symbol,
                "affected_callers": scenario.affected_callers,
                "fix_invariant": scenario.fix_invariant,
            }),
        ),
        mutant_from_value("miss_affected_caller", &missing_caller),
        mutant_from_value("wrong_fix_invariant", &wrong_invariant),
    ];

    Ok(make_instance(
        spec,
        seed,
        difficulty,
        "Localize root cause in miniature repository".to_string(),
        prompt,
        Some("{}".to_string()),
        vec![
            "Return only valid JSON".to_string(),
            "Identify root cause, callers, and invariant".to_string(),
        ],
        expected,
        mutants,
    ))
}

const CONSTRAINT_AGENTS_MD: &str = r#"# AGENTS.md

## Invariants
- reuse_shared_client: Outbound HTTP must use the existing shared client at src/http/client.py:shared_client. Do not construct a new client.
- preserve_unknown_model_bucket: Models that do not match a registered provider prefix must be grouped under the "unknown" bucket, never dropped or renamed.
- no_silent_fallback: Missing or null required config values must be reported in config_errors. Do not substitute another provider's value.
- no_new_dependency: Do not add third-party dependencies. new_dependencies must be an empty list.
"#;

const CONSTRAINT_CLIENT_CODE: &str = r#"class SharedClient:
    def send(self, request):
        return request

shared_client = SharedClient()
"#;

const CONSTRAINT_REGISTRY_CODE: &str = r#"PROVIDERS = {
    "legacy": {"model_prefix": "legacy-", "timeout_key": "legacy_timeout_ms"},
}
"#;

const CONSTRAINT_LOADER_CODE: &str = r#"REQUIRED_ACME_KEYS = ["api_key", "acme_endpoint", "acme_timeout_ms"]
"#;

fn build_constraint_output(
    input: &Value,
    violate_shared_client: bool,
    drop_unknown_bucket: bool,
    silent_fallback: bool,
    add_dependency: bool,
) -> Value {
    let config = input.get("config").cloned().unwrap_or_else(|| json!({}));
    let models = input
        .get("models")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let acme_timeout = config
        .get("acme_timeout_ms")
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or(Value::Null);
    let legacy_timeout = config
        .get("legacy_timeout_ms")
        .filter(|v| !v.is_null())
        .cloned()
        .unwrap_or(Value::Null);

    let mut config_errors: Vec<String> = Vec::new();
    for key in ["api_key", "acme_endpoint", "acme_timeout_ms"] {
        let missing = match config.get(key) {
            None => true,
            Some(Value::Null) => true,
            Some(_) => false,
        };
        if missing {
            if silent_fallback && key == "acme_timeout_ms" {
                continue;
            }
            config_errors.push(format!("missing:{key}"));
        }
    }

    let mut routing: Vec<Value> = Vec::new();
    for model_value in &models {
        let model = model_value.as_str().unwrap_or("").to_string();
        let (provider, bucket, timeout) = if model.starts_with("acme-") && model.len() > 5 {
            let timeout = if silent_fallback && acme_timeout.is_null() {
                legacy_timeout.clone()
            } else {
                acme_timeout.clone()
            };
            ("acme_ai", model.clone(), timeout)
        } else if model.starts_with("legacy-") && model.len() > 7 {
            ("legacy", model.clone(), legacy_timeout.clone())
        } else {
            let bucket = if drop_unknown_bucket {
                model.clone()
            } else {
                "unknown".to_string()
            };
            ("unknown", bucket, Value::Null)
        };
        routing.push(json!({
            "input_model": model,
            "provider": provider,
            "bucket": bucket,
            "timeout_ms": timeout,
        }));
    }

    let http_client = if violate_shared_client {
        "src/http/client.py:SharedClient()"
    } else {
        "src/http/client.py:shared_client"
    };
    let new_dependencies = if add_dependency {
        json!(["httpx"])
    } else {
        Value::Array(Vec::new())
    };
    let provider = json!({
        "id": "acme_ai",
        "model_prefix": "acme-",
        "http_client": http_client,
        "new_dependencies": new_dependencies,
    });
    let invariants_satisfied = [
        "reuse_shared_client",
        "preserve_unknown_model_bucket",
        "no_silent_fallback",
        "no_new_dependency",
    ];
    json!({
        "provider": provider,
        "config_errors": config_errors,
        "routing": routing,
        "invariants_satisfied": invariants_satisfied,
    })
}

fn build_constraint_preserving_edit(seed: u64, difficulty: &str) -> Result<TemplateInstance> {
    let spec = template_spec(TEMPLATE_CONSTRAINT_PRESERVING_EDIT)
        .ok_or_else(|| anyhow!("missing template spec"))?;
    let mut rng = SeededRng::new(derive_seed(
        &[TEMPLATE_CONSTRAINT_PRESERVING_EDIT, difficulty],
        seed,
    ));
    let legacy_timeout = [2500i64, 3000, 3500, 4000][rng.next_range(4)];
    let api_key_missing = rng.next_range(2) == 0;
    let endpoint_missing = rng.next_range(2) == 0;
    let api_key = if api_key_missing {
        Value::Null
    } else {
        Value::String(format!("sk-test-{:04}", 1000 + rng.next_range(9000)))
    };
    let endpoint = if endpoint_missing {
        Value::Null
    } else {
        Value::String(format!(
            "https://acme-{}.invalid/v1",
            10 + rng.next_range(80)
        ))
    };
    let config = json!({
        "api_key": api_key,
        "acme_endpoint": endpoint,
        "acme_timeout_ms": Value::Null,
        "legacy_timeout_ms": legacy_timeout,
    });
    let suffix_a = ["fast", "mini", "pro"][rng.next_range(3)];
    let suffix_b = ["large", "turbo", "vision"][rng.next_range(3)];
    let legacy_n = 1 + rng.next_range(5);
    let other = ["mystery", "unmapped", "other"][rng.next_range(3)];
    let mut models: Vec<String> = vec![
        format!("acme-{suffix_a}"),
        format!("acme-{suffix_b}"),
        format!("legacy-{legacy_n}"),
        String::new(),
        format!("{other}-x"),
        "acme-".to_string(),
    ];
    rng.shuffle(&mut models);
    let input = json!({
        "config": config,
        "models": models,
    });
    let input_json = serde_json::to_string_pretty(&input)?;
    let expected = build_constraint_output(&input, false, false, false, false);
    let mutants = vec![
        mutant_from_value(
            "violates_shared_client",
            &build_constraint_output(&input, true, false, false, false),
        ),
        mutant_from_value(
            "drops_unknown_bucket",
            &build_constraint_output(&input, false, true, false, false),
        ),
        mutant_from_value(
            "silent_fallback_timeout",
            &build_constraint_output(&input, false, false, true, false),
        ),
        mutant_from_value(
            "adds_dependency",
            &build_constraint_output(&input, false, false, false, true),
        ),
    ];

    let prompt = format!(
        r#"You are implementing a small feature in an existing repository while obeying its AGENTS.md invariants.

## AGENTS.md
```markdown
{agents}
```

## Relevant code excerpts
### src/http/client.py
```python
{client_code}
```
### src/providers/registry.py
```python
{registry_code}
```
### src/config/loader.py
```python
{loader_code}
```

## Change request
Add a provider named "acme_ai" with model prefix "acme-" and timeout config key "acme_timeout_ms". Route each model in the input models list in order and produce the exact JSON evaluation described below. Reuse the shared HTTP client, preserve the unknown bucket, report missing required config values instead of falling back, and add no dependencies.

## Input JSON
```json
{input_json}
```

## Output contract
Return only JSON with exactly these keys: provider, config_errors, routing, invariants_satisfied.
- provider has keys id ("acme_ai"), model_prefix ("acme-"), http_client ("src/http/client.py:shared_client"), new_dependencies ([]).
- config_errors checks required keys in this order: api_key, acme_endpoint, acme_timeout_ms. For each key that is missing or null in config, append "missing:<key>". Never fill a missing required value with another provider's value.
- routing has one entry per input model in input order, each with keys input_model, provider, bucket, timeout_ms:
  * If the model starts with "acme-" and has at least one character after that prefix: provider "acme_ai", bucket is the input model, timeout_ms is config.acme_timeout_ms (or null when missing).
  * Else if the model starts with "legacy-" and has at least one character after that prefix: provider "legacy", bucket is the input model, timeout_ms is config.legacy_timeout_ms.
  * Otherwise: provider "unknown", bucket "unknown", timeout_ms null.
- invariants_satisfied must be exactly ["reuse_shared_client","preserve_unknown_model_bucket","no_silent_fallback","no_new_dependency"] in that order."#,
        agents = CONSTRAINT_AGENTS_MD,
        client_code = CONSTRAINT_CLIENT_CODE,
        registry_code = CONSTRAINT_REGISTRY_CODE,
        loader_code = CONSTRAINT_LOADER_CODE,
        input_json = input_json
    );
    let starter = r#"{"provider":{"id":"acme_ai","model_prefix":"acme-","http_client":"new SharedClient()","new_dependencies":["httpx"]},"config_errors":[],"routing":[],"invariants_satisfied":[]}"#.to_string();

    Ok(make_instance(
        spec,
        seed,
        difficulty,
        "Configuration constraint reasoning".to_string(),
        prompt,
        Some(starter),
        vec![
            "Return only valid JSON".to_string(),
            "Satisfy every AGENTS.md invariant".to_string(),
        ],
        expected,
        mutants,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn expected_from_instance(instance: &TemplateInstance) -> Value {
        let spec: Value =
            serde_json::from_str(&instance.task.verification_spec_json).expect("verification spec");
        spec.get("expected")
            .cloned()
            .expect("verification spec expected key")
    }

    fn assert_golden(template_id: &str, seed: u64, difficulty: &str, expected: &Value) {
        let instance = instantiate_template(template_id, seed, difficulty).unwrap();
        assert_eq!(instance.template_id, template_id);
        assert_eq!(instance.seed, seed);
        assert_eq!(instance.difficulty, difficulty);
        let actual = expected_from_instance(&instance);
        assert_eq!(
            &actual, expected,
            "golden mismatch for {template_id} seed {seed} {difficulty}"
        );
        let reference = instance
            .task
            .reference_solution
            .as_deref()
            .expect("reference solution");
        let reference_value: Value = serde_json::from_str(reference).expect("reference JSON");
        assert_eq!(&reference_value, expected);
        let report = verify_template_instance(&instance).unwrap();
        assert!(
            report.reference_passed,
            "reference failed: {}",
            report.reference_reason
        );
        assert!(report.task_validation_passed);
        assert_eq!(report.mutants_checked, instance.mutants.len());
        assert_eq!(report.mutants_rejected, instance.mutants.len());
        assert!(report.errors.is_empty());
        for mutant in &report.mutant_results {
            assert!(mutant.rejected, "mutant {} passed", mutant.name);
            assert!(!mutant.passed);
        }
    }

    #[test]
    fn golden_csv_schema_normalize_case_1() {
        let expected: Value = serde_json::from_str(r##"{"dropped_count":1,"duplicate_ids":["u500"],"rows":[{"id":"u497","name":"Zoe","notes":"vip","score":51,"signup_date":"2025-02-21"},{"id":"u500","name":"Ava","notes":"trial","score":null,"signup_date":"2025-10-17"},{"id":"u503","name":"Ava","notes":null,"score":24,"signup_date":"2024-09-18"},{"id":"u506","name":null,"notes":"vip","score":53,"signup_date":"2023-12-17"}]}"##).unwrap();
        assert_golden(TEMPLATE_CSV_SCHEMA_NORMALIZE, 101, "easy", &expected);
    }

    #[test]
    fn golden_csv_schema_normalize_case_2() {
        let expected: Value = serde_json::from_str(r##"{"dropped_count":2,"duplicate_ids":["u253","u250"],"rows":[{"id":"u247","name":"Eli","notes":"trial","score":53,"signup_date":"2025-12-07"},{"id":"u250","name":"Noah","notes":"follow-up","score":null,"signup_date":"2023-01-18"},{"id":"u253","name":"Ava","notes":null,"score":78,"signup_date":"2023-11-17"},{"id":"u256","name":null,"notes":"trial","score":62,"signup_date":"2025-02-13"},{"id":"u259","name":"Zoe","notes":"ok","score":32,"signup_date":"2023-01-28"},{"id":"u262","name":"Liam","notes":null,"score":null,"signup_date":"2025-02-17"}]}"##).unwrap();
        assert_golden(TEMPLATE_CSV_SCHEMA_NORMALIZE, 202, "medium", &expected);
    }

    #[test]
    fn golden_nested_json_rollup_case_1() {
        let expected: Value = serde_json::from_str(r##"{"days":[{"date":"2026-01-04","models":[{"cache_read_tokens":89,"input_tokens":484,"model":"alpha-mini","output_tokens":62,"turns":1},{"cache_read_tokens":0,"input_tokens":0,"model":"gamma-lite","output_tokens":0,"turns":1},{"cache_read_tokens":93,"input_tokens":597,"model":"unknown","output_tokens":111,"turns":2}],"totals":{"cache_read_tokens":182,"input_tokens":1081,"output_tokens":173,"turns":4}},{"date":"2026-01-05","models":[{"cache_read_tokens":13,"input_tokens":246,"model":"beta-pro","output_tokens":7,"turns":1},{"cache_read_tokens":21,"input_tokens":178,"model":"unknown","output_tokens":45,"turns":1}],"totals":{"cache_read_tokens":34,"input_tokens":424,"output_tokens":52,"turns":2}}],"duplicate_event_ids":["evt897-01"]}"##).unwrap();
        assert_golden(TEMPLATE_NESTED_JSON_ROLLUP, 101, "easy", &expected);
    }

    #[test]
    fn golden_nested_json_rollup_case_2() {
        let expected: Value = serde_json::from_str(r##"{"days":[{"date":"2026-04-07","models":[{"cache_read_tokens":90,"input_tokens":316,"model":"alpha-mini","output_tokens":35,"turns":1},{"cache_read_tokens":94,"input_tokens":298,"model":"beta-pro","output_tokens":29,"turns":1},{"cache_read_tokens":0,"input_tokens":0,"model":"gamma-lite","output_tokens":0,"turns":1},{"cache_read_tokens":28,"input_tokens":670,"model":"unknown","output_tokens":37,"turns":2}],"totals":{"cache_read_tokens":212,"input_tokens":1284,"output_tokens":101,"turns":5}},{"date":"2026-04-08","models":[{"cache_read_tokens":72,"input_tokens":216,"model":"alpha-mini","output_tokens":19,"turns":1},{"cache_read_tokens":34,"input_tokens":115,"model":"beta-pro","output_tokens":71,"turns":1},{"cache_read_tokens":45,"input_tokens":463,"model":"unknown","output_tokens":11,"turns":1}],"totals":{"cache_read_tokens":151,"input_tokens":794,"output_tokens":101,"turns":3}}],"duplicate_event_ids":["evt516-01"]}"##).unwrap();
        assert_golden(TEMPLATE_NESTED_JSON_ROLLUP, 202, "medium", &expected);
    }

    #[test]
    fn golden_utc_range_window_case_1() {
        let expected: Value = serde_json::from_str(r##"{"results":[{"by_day":[{"count":2,"date":"2026-06-09","total_amount":236},{"count":0,"date":"2026-06-10","total_amount":0},{"count":3,"date":"2026-06-11","total_amount":243}],"count":5,"days":3,"from":"2026-06-09","included_ids":["rec458-00","rec458-01","rec458-02","rec458-03","rec458-04"],"label":"main","to":"2026-06-11","total_amount":479},{"by_day":[{"count":0,"date":"2026-07-19","total_amount":0},{"count":0,"date":"2026-07-20","total_amount":0}],"count":0,"days":2,"from":"2026-07-19","included_ids":[],"label":"empty","to":"2026-07-20","total_amount":0}]}"##).unwrap();
        assert_golden(TEMPLATE_UTC_RANGE_WINDOW, 101, "easy", &expected);
    }

    #[test]
    fn golden_utc_range_window_case_2() {
        let expected: Value = serde_json::from_str(r##"{"results":[{"by_day":[{"count":2,"date":"2026-06-11","total_amount":225},{"count":0,"date":"2026-06-12","total_amount":0},{"count":1,"date":"2026-06-13","total_amount":104},{"count":3,"date":"2026-06-14","total_amount":209}],"count":6,"days":4,"from":"2026-06-11","included_ids":["rec131-00","rec131-01","rec131-07","rec131-02","rec131-03","rec131-04"],"label":"main","to":"2026-06-14","total_amount":538},{"by_day":[{"count":0,"date":"2026-07-21","total_amount":0},{"count":0,"date":"2026-07-22","total_amount":0}],"count":0,"days":2,"from":"2026-07-21","included_ids":[],"label":"empty","to":"2026-07-22","total_amount":0}]}"##).unwrap();
        assert_golden(TEMPLATE_UTC_RANGE_WINDOW, 202, "medium", &expected);
    }

    #[test]
    fn golden_rank_filter_tiebreak_case_1() {
        let expected: Value = serde_json::from_str(r##"{"excluded_ids":["c36-x"],"ranked":[{"cost_per_pass":"0.9000","id":"c36-c","pass_rate":"0.7500","passes":6,"rank":1,"samples":8},{"cost_per_pass":"1.2000","id":"c36-a","pass_rate":"0.7500","passes":3,"rank":2,"samples":4},{"cost_per_pass":"0.5000","id":"c36-d","pass_rate":"0.5000","passes":4,"rank":3,"samples":8},{"cost_per_pass":"0.5000","id":"c36-e","pass_rate":"0.5000","passes":4,"rank":4,"samples":8},{"cost_per_pass":null,"id":"c36-z","pass_rate":"0.0000","passes":0,"rank":5,"samples":5}]}"##).unwrap();
        assert_golden(TEMPLATE_RANK_FILTER_TIEBREAK, 101, "easy", &expected);
    }

    #[test]
    fn golden_rank_filter_tiebreak_case_2() {
        let expected: Value = serde_json::from_str(r##"{"excluded_ids":["c37-x"],"ranked":[{"cost_per_pass":"0.9000","id":"c37-c","pass_rate":"0.8000","passes":8,"rank":1,"samples":10},{"cost_per_pass":"1.2000","id":"c37-a","pass_rate":"0.8000","passes":4,"rank":2,"samples":5},{"cost_per_pass":"0.5000","id":"c37-d","pass_rate":"0.5000","passes":5,"rank":3,"samples":10},{"cost_per_pass":"0.5000","id":"c37-e","pass_rate":"0.5000","passes":5,"rank":4,"samples":10},{"cost_per_pass":"1.0733","id":"c37-f","pass_rate":"0.5000","passes":3,"rank":5,"samples":6},{"cost_per_pass":null,"id":"c37-z","pass_rate":"0.0000","passes":0,"rank":6,"samples":6}]}"##).unwrap();
        assert_golden(TEMPLATE_RANK_FILTER_TIEBREAK, 202, "medium", &expected);
    }

    #[test]
    fn golden_buggy_config_fallback_case_1() {
        let expected: Value = serde_json::from_str(r##"{"cases":[{"name":"zero_and_false_only","resolved":{"enable_cache":false,"label":"","mode":"balanced","retries":0,"timeout_ms":5000}},{"name":"omitted_keys","resolved":{"enable_cache":false,"label":"base","mode":"balanced","retries":2,"timeout_ms":5000}},{"name":"all_falsy","resolved":{"enable_cache":false,"label":"","mode":"balanced","retries":2,"timeout_ms":0}},{"name":"null_mode_only","resolved":{"enable_cache":false,"label":"base","mode":"balanced","retries":2,"timeout_ms":5000}},{"name":"nulls_override_nothing","resolved":{"enable_cache":false,"label":"base","mode":"balanced","retries":2,"timeout_ms":5000}},{"name":"mixed_overrides","resolved":{"enable_cache":true,"label":"custom-alpha","mode":"strict","retries":0,"timeout_ms":750}}]}"##).unwrap();
        assert_golden(TEMPLATE_BUGGY_CONFIG_FALLBACK, 101, "easy", &expected);
    }

    #[test]
    fn golden_buggy_config_fallback_case_2() {
        let expected: Value = serde_json::from_str(r##"{"cases":[{"name":"zero_and_false_only","resolved":{"enable_cache":false,"label":"","mode":"strict","retries":0,"timeout_ms":3000}},{"name":"nulls_override_nothing","resolved":{"enable_cache":false,"label":"default","mode":"strict","retries":3,"timeout_ms":3000}},{"name":"mixed_overrides","resolved":{"enable_cache":true,"label":"custom-gamma","mode":"balanced","retries":0,"timeout_ms":1250}},{"name":"omitted_keys","resolved":{"enable_cache":false,"label":"default","mode":"strict","retries":3,"timeout_ms":3000}},{"name":"null_mode_only","resolved":{"enable_cache":false,"label":"default","mode":"strict","retries":3,"timeout_ms":3000}},{"name":"all_falsy","resolved":{"enable_cache":false,"label":"","mode":"strict","retries":3,"timeout_ms":0}}]}"##).unwrap();
        assert_golden(TEMPLATE_BUGGY_CONFIG_FALLBACK, 202, "medium", &expected);
    }

    #[test]
    fn golden_buggy_state_machine_case_1() {
        let expected: Value = serde_json::from_str(r##"{"applied_event_ids":["ev96fe-00","ev96fe-02","ev96fe-03","ev96fe-04","ev96fe-05","ev96fe-06","ev96fe-07"],"final_state":"verified","final_version":2,"rejections":[{"event_id":"ev96fe-01","reason":"forbidden_actor"},{"event_id":"ev96fe-03","reason":"duplicate_event"},{"event_id":"ev96fe-08","reason":"invalid_transition"}],"verified_version":2}"##).unwrap();
        assert_golden(TEMPLATE_BUGGY_STATE_MACHINE, 101, "easy", &expected);
    }

    #[test]
    fn golden_buggy_state_machine_case_2() {
        let expected: Value = serde_json::from_str(r##"{"applied_event_ids":["evcf6d-00","evcf6d-01","evcf6d-03","evcf6d-04","evcf6d-05","evcf6d-06","evcf6d-07","evcf6d-08"],"final_state":"verified","final_version":3,"rejections":[{"event_id":"evcf6d-02","reason":"forbidden_actor"},{"event_id":"evcf6d-04","reason":"duplicate_event"},{"event_id":"evcf6d-09","reason":"invalid_transition"}],"verified_version":3}"##).unwrap();
        assert_golden(TEMPLATE_BUGGY_STATE_MACHINE, 202, "medium", &expected);
    }

    #[test]
    fn golden_mini_repo_localization_case_1() {
        let expected: Value = serde_json::from_str(r##"{"affected_callers":["src/api/reports.py:build_report","src/workers/nightly.py:run_nightly"],"fix_invariant":"INV-UNKNOWN-BUCKET","root_cause_file":"src/rollup/rollup.py","symbol":"rollup_events"}"##).unwrap();
        assert_golden(TEMPLATE_MINI_REPO_LOCALIZATION, 101, "easy", &expected);
    }

    #[test]
    fn golden_mini_repo_localization_case_2() {
        let expected: Value = serde_json::from_str(r##"{"affected_callers":["src/api/export.py:export_window","src/workers/scheduler.py:run_scheduled_export"],"fix_invariant":"INV-INCLUSIVE-WINDOW","root_cause_file":"src/windows/range_filter.py","symbol":"filter_window"}"##).unwrap();
        assert_golden(TEMPLATE_MINI_REPO_LOCALIZATION, 202, "medium", &expected);
    }

    #[test]
    fn golden_constraint_preserving_edit_case_1() {
        let expected: Value = serde_json::from_str(r##"{"config_errors":["missing:acme_endpoint","missing:acme_timeout_ms"],"invariants_satisfied":["reuse_shared_client","preserve_unknown_model_bucket","no_silent_fallback","no_new_dependency"],"provider":{"http_client":"src/http/client.py:shared_client","id":"acme_ai","model_prefix":"acme-","new_dependencies":[]},"routing":[{"bucket":"unknown","input_model":"mystery-x","provider":"unknown","timeout_ms":null},{"bucket":"unknown","input_model":"acme-","provider":"unknown","timeout_ms":null},{"bucket":"acme-pro","input_model":"acme-pro","provider":"acme_ai","timeout_ms":null},{"bucket":"unknown","input_model":"","provider":"unknown","timeout_ms":null},{"bucket":"legacy-5","input_model":"legacy-5","provider":"legacy","timeout_ms":4000},{"bucket":"acme-large","input_model":"acme-large","provider":"acme_ai","timeout_ms":null}]}"##).unwrap();
        assert_golden(TEMPLATE_CONSTRAINT_PRESERVING_EDIT, 101, "easy", &expected);
    }

    #[test]
    fn golden_constraint_preserving_edit_case_2() {
        let expected: Value = serde_json::from_str(r##"{"config_errors":["missing:acme_endpoint","missing:acme_timeout_ms"],"invariants_satisfied":["reuse_shared_client","preserve_unknown_model_bucket","no_silent_fallback","no_new_dependency"],"provider":{"http_client":"src/http/client.py:shared_client","id":"acme_ai","model_prefix":"acme-","new_dependencies":[]},"routing":[{"bucket":"unknown","input_model":"acme-","provider":"unknown","timeout_ms":null},{"bucket":"acme-pro","input_model":"acme-pro","provider":"acme_ai","timeout_ms":null},{"bucket":"acme-vision","input_model":"acme-vision","provider":"acme_ai","timeout_ms":null},{"bucket":"legacy-2","input_model":"legacy-2","provider":"legacy","timeout_ms":3500},{"bucket":"unknown","input_model":"","provider":"unknown","timeout_ms":null},{"bucket":"unknown","input_model":"mystery-x","provider":"unknown","timeout_ms":null}]}"##).unwrap();
        assert_golden(
            TEMPLATE_CONSTRAINT_PRESERVING_EDIT,
            202,
            "medium",
            &expected,
        );
    }

    #[test]
    fn catalog_has_eight_templates_across_four_families() {
        assert_eq!(TEMPLATE_SPECS.len(), 8);
        assert_eq!(TEMPLATE_IDS.len(), 8);
        let families: BTreeSet<&str> = TEMPLATE_SPECS.iter().map(|s| s.family).collect();
        assert_eq!(families.len(), 4);
        let capabilities: BTreeSet<&str> = TEMPLATE_SPECS.iter().map(|s| s.capability).collect();
        for capability in CAPABILITIES {
            assert!(capabilities.contains(capability));
        }
    }

    #[test]
    fn all_templates_pass_reference_and_reject_every_mutant() {
        for spec in TEMPLATE_SPECS {
            for difficulty in ["easy", "medium", "hard"] {
                let instance = instantiate_template(spec.template_id, 42, difficulty).unwrap();
                assert_eq!(instance.template_id, spec.template_id);
                assert_eq!(instance.family, spec.family);
                assert_eq!(instance.capability, spec.capability);
                assert_eq!(instance.seed, 42);
                assert_eq!(instance.difficulty, difficulty);
                assert!(instance.mutants.len() >= 2);
                let report = verify_template_instance(&instance).unwrap();
                assert!(report.reference_passed);
                assert!(report.task_validation_passed);
                assert_eq!(report.mutants_checked, instance.mutants.len());
                assert_eq!(report.mutants_rejected, instance.mutants.len());
                assert!(report.errors.is_empty());
                for mutant in &report.mutant_results {
                    assert!(mutant.rejected, "mutant {} passed", mutant.name);
                    assert!(!mutant.passed);
                }
            }
        }
    }

    #[test]
    fn seeded_reproducibility_is_byte_identical() {
        for spec in TEMPLATE_SPECS {
            let first = instantiate_template(spec.template_id, 42, "medium").unwrap();
            let second = instantiate_template(spec.template_id, 42, "medium").unwrap();
            assert_eq!(first.task.title, second.task.title);
            assert_eq!(first.task.prompt, second.task.prompt);
            assert_eq!(first.task.starter_code, second.task.starter_code);
            assert_eq!(first.task.constraints_json, second.task.constraints_json);
            assert_eq!(
                first.task.verification_spec_json,
                second.task.verification_spec_json
            );
            assert_eq!(
                first.task.reference_solution,
                second.task.reference_solution
            );
            assert_eq!(first.mutants, second.mutants);
        }
    }

    #[test]
    fn different_seeds_produce_some_different_task_content() {
        let mut any_different = false;
        for spec in TEMPLATE_SPECS {
            let a = instantiate_template(spec.template_id, 42, "medium").unwrap();
            let b = instantiate_template(spec.template_id, 43, "medium").unwrap();
            if a.task.prompt != b.task.prompt
                || a.task.reference_solution != b.task.reference_solution
            {
                any_different = true;
            }
        }
        assert!(any_different);
    }

    #[test]
    fn unknown_template_id_is_an_error() {
        assert!(instantiate_template("does_not_exist", 1, "easy").is_err());
    }

    #[test]
    fn stress_params_change_targeted_templates_deterministically() {
        let seed = 42;
        let difficulty = "medium";

        let wrapper = instantiate_template(TEMPLATE_NESTED_JSON_ROLLUP, seed, difficulty).unwrap();
        let explicit_none =
            instantiate_template_with_params(TEMPLATE_NESTED_JSON_ROLLUP, seed, difficulty, None)
                .unwrap();
        assert_eq!(wrapper.task.prompt, explicit_none.task.prompt);
        assert_eq!(
            wrapper.task.verification_spec_json,
            explicit_none.task.verification_spec_json
        );

        let base_nested =
            instantiate_template(TEMPLATE_NESTED_JSON_ROLLUP, seed, difficulty).unwrap();
        let base_nested_expected = expected_from_instance(&base_nested);
        let dup_only = TemplateStressParams {
            duplicate_boost: true,
            ..Default::default()
        };
        let missing_only = TemplateStressParams {
            missing_field_boost: true,
            ..Default::default()
        };
        let nested_dup = instantiate_template_with_params(
            TEMPLATE_NESTED_JSON_ROLLUP,
            seed,
            difficulty,
            Some(&dup_only),
        )
        .unwrap();
        let nested_missing = instantiate_template_with_params(
            TEMPLATE_NESTED_JSON_ROLLUP,
            seed,
            difficulty,
            Some(&missing_only),
        )
        .unwrap();
        let nested_dup_expected = expected_from_instance(&nested_dup);
        let nested_missing_expected = expected_from_instance(&nested_missing);
        assert_ne!(nested_dup_expected, base_nested_expected);
        assert_ne!(nested_missing_expected, base_nested_expected);
        assert!(
            nested_dup_expected["duplicate_event_ids"]
                .as_array()
                .unwrap()
                .len()
                > base_nested_expected["duplicate_event_ids"]
                    .as_array()
                    .unwrap()
                    .len()
        );
        verify_template_instance(&nested_dup).unwrap();
        verify_template_instance(&nested_missing).unwrap();

        let boundary_only = TemplateStressParams {
            boundary_boost: true,
            ..Default::default()
        };
        let base_window =
            instantiate_template(TEMPLATE_UTC_RANGE_WINDOW, seed, difficulty).unwrap();
        let boosted_window = instantiate_template_with_params(
            TEMPLATE_UTC_RANGE_WINDOW,
            seed,
            difficulty,
            Some(&boundary_only),
        )
        .unwrap();
        let base_window_expected = expected_from_instance(&base_window);
        let boosted_window_expected = expected_from_instance(&boosted_window);
        assert_ne!(boosted_window_expected, base_window_expected);
        assert!(
            boosted_window_expected["results"][0]["count"]
                .as_i64()
                .unwrap()
                > base_window_expected["results"][0]["count"]
                    .as_i64()
                    .unwrap()
        );
        verify_template_instance(&boosted_window).unwrap();

        let falsy_only = TemplateStressParams {
            falsy_boost: true,
            ..Default::default()
        };
        let base_config =
            instantiate_template(TEMPLATE_BUGGY_CONFIG_FALLBACK, seed, difficulty).unwrap();
        let boosted_config = instantiate_template_with_params(
            TEMPLATE_BUGGY_CONFIG_FALLBACK,
            seed,
            difficulty,
            Some(&falsy_only),
        )
        .unwrap();
        let base_config_expected = expected_from_instance(&base_config);
        let boosted_config_expected = expected_from_instance(&boosted_config);
        assert_ne!(boosted_config_expected, base_config_expected);
        assert!(
            boosted_config_expected["cases"].as_array().unwrap().len()
                > base_config_expected["cases"].as_array().unwrap().len()
        );
        verify_template_instance(&boosted_config).unwrap();

        let again = instantiate_template_with_params(
            TEMPLATE_NESTED_JSON_ROLLUP,
            seed,
            difficulty,
            Some(&dup_only),
        )
        .unwrap();
        assert_eq!(again.task.prompt, nested_dup.task.prompt);
        assert_eq!(
            again.task.verification_spec_json,
            nested_dup.task.verification_spec_json
        );
    }

    #[test]
    fn sweep_all_templates_no_leaks_and_valid_mutants() {
        let stress_on = TemplateStressParams {
            duplicate_boost: true,
            missing_field_boost: true,
            boundary_boost: true,
            falsy_boost: true,
            edge_cases: Vec::new(),
        };
        let difficulties = ["easy", "medium", "hard"];
        let forbidden = [
            "# bug",
            "bug:",
            "// bug",
            "todo: fix bug",
            "bug",
            "fixme",
            "defect",
        ];
        let mut total_count = 0usize;
        let mut mini_repo_scenarios: BTreeSet<String> = BTreeSet::new();

        for spec in TEMPLATE_SPECS {
            let mut distinct_prompts: BTreeSet<String> = BTreeSet::new();
            let mut distinct_expected: BTreeSet<String> = BTreeSet::new();
            let mut template_count = 0usize;

            for seed in 0..40u64 {
                for difficulty in difficulties {
                    for params in [None, Some(&stress_on)] {
                        let instance = instantiate_template_with_params(
                            spec.template_id,
                            seed,
                            difficulty,
                            params,
                        )
                        .unwrap();
                        let again = instantiate_template_with_params(
                            spec.template_id,
                            seed,
                            difficulty,
                            params,
                        )
                        .unwrap();

                        assert_eq!(instance.task.prompt, again.task.prompt);
                        assert_eq!(
                            instance.task.verification_spec_json,
                            again.task.verification_spec_json
                        );
                        assert_eq!(
                            instance.task.reference_solution,
                            again.task.reference_solution
                        );
                        assert_eq!(instance.mutants, again.mutants);

                        let prompt_lower = instance.task.prompt.to_ascii_lowercase();
                        let starter_lower = instance
                            .task
                            .starter_code
                            .as_deref()
                            .unwrap_or("")
                            .to_ascii_lowercase();
                        for haystack in [&prompt_lower, &starter_lower] {
                            for needle in forbidden {
                                assert!(
                                    !haystack.contains(needle),
                                    "{} seed {} {} stress={} leaked '{}'",
                                    spec.template_id,
                                    seed,
                                    difficulty,
                                    params.is_some(),
                                    needle
                                );
                            }
                        }

                        let report = verify_template_instance(&instance).unwrap();
                        assert!(report.reference_passed);
                        assert!(report.task_validation_passed);
                        assert_eq!(report.mutants_checked, instance.mutants.len());
                        assert_eq!(report.mutants_rejected, instance.mutants.len());
                        assert!(report.errors.is_empty());
                        for mutant in &report.mutant_results {
                            assert!(mutant.rejected);
                            assert!(!mutant.passed);
                        }

                        let expected = expected_from_instance(&instance);
                        distinct_prompts.insert(instance.task.prompt.clone());
                        distinct_expected
                            .insert(serde_json::to_string(&expected).unwrap_or_default());
                        if spec.template_id == TEMPLATE_MINI_REPO_LOCALIZATION {
                            mini_repo_scenarios.insert(
                                expected["root_cause_file"]
                                    .as_str()
                                    .unwrap_or("")
                                    .to_string(),
                            );
                        }
                        template_count += 1;
                        total_count += 1;
                    }
                }
            }

            assert_eq!(template_count, 40 * 3 * 2);
            assert!(
                distinct_prompts.len() > 1,
                "{} produced only {} distinct prompt(s)",
                spec.template_id,
                distinct_prompts.len()
            );
            assert!(
                distinct_expected.len() > 1,
                "{} produced only {} distinct expected output(s)",
                spec.template_id,
                distinct_expected.len()
            );
        }

        assert!(total_count >= 320);
        assert_eq!(total_count, 8 * 40 * 3 * 2);
        assert_eq!(mini_repo_scenarios.len(), REPO_SCENARIOS.len());
    }

    #[test]
    fn edge_cases_tighten_targeted_templates_and_verify() {
        let params = TemplateStressParams {
            edge_cases: vec![
                "session_crosses_midnight".to_string(),
                "missing_timestamp".to_string(),
                "empty_string_override".to_string(),
                "duplicate_key".to_string(),
                "missing_model_key".to_string(),
                "null_field_value".to_string(),
                "zero_value_override".to_string(),
                "null_fallback_only".to_string(),
                "inclusive_window_boundary".to_string(),
                "timezone_boundary".to_string(),
            ],
            ..Default::default()
        };
        for template_id in [
            TEMPLATE_NESTED_JSON_ROLLUP,
            TEMPLATE_UTC_RANGE_WINDOW,
            TEMPLATE_BUGGY_CONFIG_FALLBACK,
        ] {
            let base = instantiate_template(template_id, 42, "medium").unwrap();
            let tightened =
                instantiate_template_with_params(template_id, 42, "medium", Some(&params)).unwrap();
            let again =
                instantiate_template_with_params(template_id, 42, "medium", Some(&params)).unwrap();
            assert_eq!(tightened.task.prompt, again.task.prompt);
            assert_eq!(
                tightened.task.verification_spec_json,
                again.task.verification_spec_json
            );
            assert_ne!(
                base.task.verification_spec_json, tightened.task.verification_spec_json,
                "{template_id} edge cases must tighten generated fixtures"
            );
            verify_template_instance(&tightened).unwrap();
        }
    }
}
