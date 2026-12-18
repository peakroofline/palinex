//! Environment Lab: historical environment candidate discovery, transparent
//! readiness checklists, constrained reconstruction/pre-flight checks and
//! redacted manifests for Benchmark Studio.
//!
//! Integration with the application router is intentionally done outside this
//! module by the integrator:
//! - `mod environments;` in `src/main.rs`
//! - migration `008_environments_lab.sql` registered in `src/database.rs`
//! - `.merge(crate::environments::routes())` before `.with_state(state)` in
//!   `src/server.rs`.

pub mod api;
pub mod backend;
pub mod discovery;
pub mod executor;
pub mod readiness;
pub mod reconstruct;

use chrono::Utc;
use serde::{Deserialize, Serialize};

pub const ENVIRONMENTS_SCHEMA_VERSION: &str = "1";

pub const ORIGIN_RECONSTRUCTED: &str = "reconstructed";
pub const ORIGIN_DERIVED: &str = "derived";
pub const ORIGIN_SYNTHETIC: &str = "synthetic";

pub const REQUIRED_RECONSTRUCTION_ITEMS: &[&str] = &[
    "developer_objective",
    "repository_available",
    "programming_language",
    "historical_test_evidence",
    "starting_commit",
    "dependency_specification",
];

pub fn normalize_origin(raw: &str) -> String {
    match raw.trim().to_lowercase().as_str() {
        "derived" => ORIGIN_DERIVED.to_string(),
        "synthetic" => ORIGIN_SYNTHETIC.to_string(),
        _ => ORIGIN_RECONSTRUCTED.to_string(),
    }
}

pub fn origin_label(origin: &str) -> &'static str {
    match origin.trim().to_lowercase().as_str() {
        "derived" => "Derived",
        "synthetic" => "Synthetic",
        _ => "Reconstructed",
    }
}

pub fn origin_description(origin: &str) -> &'static str {
    match origin.trim().to_lowercase().as_str() {
        "derived" => {
            "Derived from historical task evidence; not an exact replay of the original session."
        }
        "synthetic" => "Synthetic fixture environment; not derived from historical sessions.",
        _ => {
            "Reconstructed candidate anchored to a historical session and local repository evidence."
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ChecklistStatus {
    Available,
    Partial,
    Missing,
}

impl ChecklistStatus {
    #[allow(dead_code)] // stable string form kept for API/serialization parity
    pub fn as_str(self) -> &'static str {
        match self {
            ChecklistStatus::Available => "available",
            ChecklistStatus::Partial => "partial",
            ChecklistStatus::Missing => "missing",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChecklistItem {
    pub key: String,
    pub label: String,
    pub status: ChecklistStatus,
    pub detail: String,
    #[serde(default)]
    pub evidence: Vec<String>,
}

impl ChecklistItem {
    pub fn new(
        key: impl Into<String>,
        label: impl Into<String>,
        status: ChecklistStatus,
        detail: impl Into<String>,
        evidence: Vec<String>,
    ) -> Self {
        Self {
            key: key.into(),
            label: label.into(),
            status,
            detail: detail.into(),
            evidence,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ReadinessSummary {
    pub reconstruction_ready: bool,
    pub independently_verified: bool,
    pub available_count: i64,
    pub partial_count: i64,
    pub missing_count: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggested_base_commit: Option<String>,
    pub required_items: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct EnvironmentSummary {
    pub discovered_candidates: i64,
    pub workspace_available: i64,
    pub acceptance_evidence: i64,
    pub reconstruction_ready: i64,
    pub independently_verified: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CandidateCommit {
    pub sha: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub committed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentRecord {
    pub id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project_name: Option<String>,
    pub name: String,
    pub origin: String,
    pub origin_label: String,
    pub origin_description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verify_cmd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_patch: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_patch: Option<String>,
    #[serde(default)]
    pub fail_to_pass_verified: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_verified_at: Option<String>,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verifier_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spec_json: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readiness_json: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checklist_json: Option<String>,
    pub docker_available: bool,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub checklist: Vec<ChecklistItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub readiness: Option<ReadinessSummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spec: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentDetail {
    #[serde(flatten)]
    pub environment: EnvironmentRecord,
    #[serde(default)]
    pub candidate_commits: Vec<CandidateCommit>,
    #[serde(default)]
    pub dependency_chips: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_cmd_warning: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvironmentInventoryResponse {
    pub summary: EnvironmentSummary,
    pub environments: Vec<EnvironmentRecord>,
}

pub fn now_rfc3339() -> String {
    Utc::now().to_rfc3339()
}

pub fn checklist_from_json(raw: Option<&str>) -> Vec<ChecklistItem> {
    raw.and_then(|s| serde_json::from_str::<Vec<ChecklistItem>>(s).ok())
        .unwrap_or_default()
}

pub fn readiness_from_json(raw: Option<&str>) -> Option<ReadinessSummary> {
    raw.and_then(|s| serde_json::from_str::<ReadinessSummary>(s).ok())
}

pub fn summarize_checklist(checklist: &[ChecklistItem], status: &str) -> EnvironmentSummary {
    let mut summary = EnvironmentSummary {
        discovered_candidates: 1,
        ..Default::default()
    };
    for item in checklist {
        if item.key == "repository_available" && item.status == ChecklistStatus::Available {
            summary.workspace_available = 1;
        }
        if item.key == "historical_test_evidence" && item.status == ChecklistStatus::Available {
            summary.acceptance_evidence = 1;
        }
    }
    let required_available = REQUIRED_RECONSTRUCTION_ITEMS.iter().all(|key| {
        checklist
            .iter()
            .find(|i| i.key == *key)
            .map(|i| i.status == ChecklistStatus::Available)
            .unwrap_or(false)
    });
    let verifier_available = checklist
        .iter()
        .find(|i| i.key == "independent_verifier")
        .map(|i| i.status == ChecklistStatus::Available)
        .unwrap_or(false);
    summary.reconstruction_ready = if required_available { 1 } else { 0 };
    summary.independently_verified =
        if status.trim().eq_ignore_ascii_case("verified") || verifier_available {
            1
        } else {
            0
        };
    summary
}

pub fn add_summary_counts(total: &mut EnvironmentSummary, row: &EnvironmentSummary) {
    total.discovered_candidates += row.discovered_candidates;
    total.workspace_available += row.workspace_available;
    total.acceptance_evidence += row.acceptance_evidence;
    total.reconstruction_ready += row.reconstruction_ready;
    total.independently_verified += row.independently_verified;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_labels_are_transparent() {
        assert_eq!(origin_label("reconstructed"), "Reconstructed");
        assert_eq!(origin_label("derived"), "Derived");
        assert_eq!(origin_label("synthetic"), "Synthetic");
        assert!(origin_description("derived").contains("not an exact replay"));
    }

    #[test]
    fn summary_counts_required_items_without_requiring_independent_verifier() {
        let checklist = vec![
            ChecklistItem::new(
                "developer_objective",
                "Objective",
                ChecklistStatus::Available,
                "",
                vec![],
            ),
            ChecklistItem::new(
                "repository_available",
                "Repo",
                ChecklistStatus::Available,
                "",
                vec![],
            ),
            ChecklistItem::new(
                "programming_language",
                "Language",
                ChecklistStatus::Available,
                "",
                vec![],
            ),
            ChecklistItem::new(
                "historical_test_evidence",
                "Tests",
                ChecklistStatus::Available,
                "",
                vec![],
            ),
            ChecklistItem::new(
                "starting_commit",
                "Commit",
                ChecklistStatus::Available,
                "",
                vec![],
            ),
            ChecklistItem::new(
                "dependency_specification",
                "Deps",
                ChecklistStatus::Available,
                "",
                vec![],
            ),
            ChecklistItem::new(
                "independent_verifier",
                "Verifier",
                ChecklistStatus::Partial,
                "",
                vec![],
            ),
        ];
        let s = summarize_checklist(&checklist, "candidate");
        assert_eq!(s.workspace_available, 1);
        assert_eq!(s.acceptance_evidence, 1);
        assert_eq!(s.reconstruction_ready, 1);
        assert_eq!(s.independently_verified, 0);
    }
}
