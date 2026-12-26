//! Shared schema/types for Benchmark Studio and the Live Arena.
//!
//! Public task definitions are kept separate from hidden verification specs
//! and reference solutions in API responses and import/export formats.

use anyhow::{anyhow, Result};
use chrono::Utc;
use serde::{Deserialize, Serialize};

pub const BENCHMARK_EXPORT_FORMAT: &str = "palinex-benchmark-v1";

pub const VALID_ORIGINS: &[&str] = &["synthetic", "derived", "reconstructed", "imported"];

pub const VALID_VERIFICATION_TYPES: &[&str] = &[
    "exact_match",
    "json_schema",
    "json_compare",
    "numeric_tolerance",
    "text_transform",
    "regex_match",
    "git_patch_test",
];

pub fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

pub fn validate_verification_type(value: &str) -> Result<()> {
    // `python_exec` is valid in a file, but models are not asked to write it.
    if VALID_VERIFICATION_TYPES.contains(&value) || value == "python_exec" {
        Ok(())
    } else {
        Err(anyhow!(
            "verification_type '{}' must be one of {:?}",
            value,
            VALID_VERIFICATION_TYPES
        ))
    }
}

pub fn validate_origin(value: &str) -> Result<()> {
    if VALID_ORIGINS.contains(&value) {
        Ok(())
    } else {
        Err(anyhow!(
            "origin '{}' must be one of {:?}",
            value,
            VALID_ORIGINS
        ))
    }
}

pub fn normalize_origin(value: Option<&str>, default: &str) -> String {
    value
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| VALID_ORIGINS.contains(&s.as_str()))
        .unwrap_or_else(|| default.to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Benchmark {
    pub id: i64,
    pub name: String,
    pub description: Option<String>,
    pub version: String,
    pub origin: String,
    pub language: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub task_count: i64,
    #[serde(default)]
    pub has_executable_tasks: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkTaskPublic {
    pub id: i64,
    pub benchmark_id: i64,
    pub title: String,
    pub category: Option<String>,
    pub difficulty: Option<String>,
    pub origin: String,
    pub source_session_id: Option<String>,
    pub prompt: String,
    pub starter_code: Option<String>,
    pub constraints_json: String,
    pub validation_status: String,
    pub validation_report_json: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HiddenTest {
    pub task_id: i64,
    pub verification_type: String,
    pub verification_spec_json: String,
    pub reference_solution: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkTaskFull {
    pub id: i64,
    pub benchmark_id: i64,
    pub title: String,
    pub category: Option<String>,
    pub difficulty: Option<String>,
    pub origin: String,
    pub source_session_id: Option<String>,
    pub prompt: String,
    pub starter_code: Option<String>,
    pub constraints_json: String,
    pub verification_type: String,
    pub verification_spec_json: String,
    pub reference_solution: Option<String>,
    pub validation_status: String,
    pub validation_report_json: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkDetail {
    pub benchmark: Benchmark,
    pub tasks: Vec<BenchmarkTaskPublic>,
    pub hidden_tests: Vec<HiddenTest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewBenchmark {
    pub name: String,
    pub description: Option<String>,
    pub version: Option<String>,
    pub origin: Option<String>,
    pub language: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewBenchmarkTask {
    pub title: String,
    pub category: Option<String>,
    pub difficulty: Option<String>,
    pub origin: Option<String>,
    pub source_session_id: Option<String>,
    pub prompt: String,
    pub starter_code: Option<String>,
    pub constraints_json: Option<String>,
    pub verification_type: String,
    pub verification_spec_json: String,
    pub reference_solution: Option<String>,
    pub validation_status: Option<String>,
    pub validation_report_json: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneratedTask {
    pub title: String,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub difficulty: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub starter_code: Option<String>,
    #[serde(default)]
    pub constraints: Vec<String>,
    pub verification_type: String,
    pub verification_spec: serde_json::Value,
    pub reference_solution: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GeneratedTasksResponse {
    pub tasks: Vec<GeneratedTask>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct GenerateNlRequest {
    pub description: String,
    #[serde(default)]
    pub count: Option<usize>,
    #[serde(default)]
    pub difficulty: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FromSessionRequest {
    pub session_id: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidateBenchmarkResponse {
    pub benchmark_id: i64,
    pub validated: usize,
    pub failed_validation: usize,
    pub tasks: Vec<BenchmarkTaskPublic>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortableBenchmarkMeta {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default = "default_version")]
    pub version: String,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub language: Option<String>,
}

fn default_version() -> String {
    "1".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortableTask {
    pub task_ref: String,
    pub title: String,
    #[serde(default)]
    pub category: Option<String>,
    #[serde(default)]
    pub difficulty: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
    #[serde(default)]
    pub source_session_id: Option<String>,
    pub prompt: String,
    #[serde(default)]
    pub starter_code: Option<String>,
    #[serde(default)]
    pub constraints: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortableHiddenTest {
    pub task_ref: String,
    pub verification_type: String,
    pub verification_spec: serde_json::Value,
    #[serde(default)]
    pub reference_solution: Option<String>,
    #[serde(default)]
    pub validation_status: Option<String>,
    #[serde(default)]
    pub validation_report: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortableBenchmark {
    pub format: String,
    pub benchmark: PortableBenchmarkMeta,
    pub tasks: Vec<PortableTask>,
    pub hidden_tests: Vec<PortableHiddenTest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportBenchmarkResponse {
    pub benchmark: BenchmarkDetail,
    pub imported_tasks: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartContextAbRequest {
    pub benchmark_id: i64,
    pub models: Vec<String>,
    #[serde(default)]
    pub artifact_id: Option<i64>,
    #[serde(default)]
    pub optimized_context: Option<String>,
    #[serde(default)]
    pub context_label: Option<String>,
    #[serde(default)]
    pub attempts_per_task: Option<i64>,
    #[serde(default)]
    pub concurrency: Option<i64>,
    #[serde(default)]
    pub max_output_tokens: Option<i64>,
    #[serde(default)]
    pub spend_limit_usd: Option<f64>,
    #[serde(default)]
    pub allow_local_exec: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ValidateBenchmarkRequest {
    pub run_execution_check: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartContextAbResponse {
    pub id: i64,
    pub benchmark_id: i64,
    pub baseline_run_id: i64,
    pub optimized_run_id: i64,
    pub artifact_id: Option<i64>,
    pub artifact_title: Option<String>,
    pub status: String,
}

pub fn parse_constraints_json(raw: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(raw).unwrap_or_default()
}

pub fn constraints_to_json(constraints: &[String]) -> String {
    serde_json::to_string(constraints).unwrap_or_else(|_| "[]".to_string())
}

pub fn parse_json_value(raw: &str) -> serde_json::Value {
    serde_json::from_str(raw).unwrap_or(serde_json::Value::Null)
}
