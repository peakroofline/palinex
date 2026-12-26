//! Local context optimizer and reusable artifact generator.
//!
//! The optimizer selects deterministic evidence from SQLite, redacts every
//! outbound string locally, uses the shared Fireworks inference client with
//! `analysis_cache`, produces reviewable unified diffs, and applies or reverts
//! files only inside a canonical project root.

pub mod api;
pub mod apply;
pub mod context;
pub mod generator;

#[cfg(test)]
mod tests;

use anyhow::{anyhow, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::redaction::{RedactionPolicy, RedactionReport, Redactor, REDACTION_VERSION};
use crate::tasks::sha256_hex;

pub const OPTIMIZER_PROMPT_VERSION: &str = "optimizer_artifact_v1";
pub const OPTIMIZER_SCHEMA_VERSION: &str = "1";
pub const OPTIMIZER_SCHEMA_NAME: &str = "palinex_optimizer_artifact";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactType {
    AgentsMd,
    ClaudeMd,
    RepoMap,
    TroubleshootingMd,
    HandoffMd,
    SkillDraft,
}

impl ArtifactType {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "agents_md" => Some(Self::AgentsMd),
            "claude_md" => Some(Self::ClaudeMd),
            "repo_map" => Some(Self::RepoMap),
            "troubleshooting_md" => Some(Self::TroubleshootingMd),
            "handoff_md" => Some(Self::HandoffMd),
            "skill_draft" => Some(Self::SkillDraft),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::AgentsMd => "agents_md",
            Self::ClaudeMd => "claude_md",
            Self::RepoMap => "repo_map",
            Self::TroubleshootingMd => "troubleshooting_md",
            Self::HandoffMd => "handoff_md",
            Self::SkillDraft => "skill_draft",
        }
    }

    pub fn default_target_path(self) -> &'static str {
        match self {
            Self::AgentsMd => "AGENTS.md",
            Self::ClaudeMd => "CLAUDE.md",
            Self::RepoMap => "REPO_MAP.md",
            Self::TroubleshootingMd => "TROUBLESHOOTING.md",
            Self::HandoffMd => "HANDOFF.md",
            Self::SkillDraft => "SKILL.md",
        }
    }

    pub fn display_title(self) -> &'static str {
        match self {
            Self::AgentsMd => "AGENTS.md",
            Self::ClaudeMd => "CLAUDE.md",
            Self::RepoMap => "REPO_MAP.md",
            Self::TroubleshootingMd => "TROUBLESHOOTING.md",
            Self::HandoffMd => "HANDOFF.md",
            Self::SkillDraft => "SKILL.md",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TokenBudget {
    Compact,
    #[default]
    Standard,
    Detailed,
}

impl TokenBudget {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "compact" => Some(Self::Compact),
            "standard" => Some(Self::Standard),
            "detailed" => Some(Self::Detailed),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Standard => "standard",
            Self::Detailed => "detailed",
        }
    }

    pub fn max_tokens(self) -> usize {
        match self {
            Self::Compact => 500,
            Self::Standard => 1_500,
            Self::Detailed => 4_000,
        }
    }

    pub fn max_chars(self) -> usize {
        self.max_tokens() * 4
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectInfo {
    pub id: i64,
    pub requested_project_id: i64,
    pub name: String,
    pub root_path: String,
    pub git_remote: Option<String>,
    pub primary_language: Option<String>,
    pub manifests: Vec<String>,
    pub has_agents_md: bool,
    pub has_claude_md: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct EvidenceCounts {
    pub sessions_scoped: i64,
    pub events_scanned: i64,
    pub files_read_total: i64,
    pub repeated_read_files: i64,
    pub repeated_read_events: i64,
    pub error_events_total: i64,
    pub recurring_error_patterns: i64,
    pub recurring_error_events: i64,
    pub repeated_commands: i64,
    pub repeated_command_events: i64,
    pub human_corrections: i64,
    pub interrupted_sessions: i64,
    pub manifests: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EvidenceItem {
    #[serde(default)]
    pub evidence_id: String,
    pub kind: String,
    pub summary: String,
    pub count: i64,
    pub distinct_sessions: i64,
    #[serde(default)]
    pub session_ids: Vec<String>,
    #[serde(default)]
    pub event_ids: Vec<i64>,
    pub last_observed: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct EvidenceBundle {
    pub counts: EvidenceCounts,
    #[serde(default)]
    pub items: Vec<EvidenceItem>,
}

impl EvidenceBundle {
    pub fn assign_evidence_ids(&mut self) {
        for (idx, item) in self.items.iter_mut().enumerate() {
            item.evidence_id = format!("E{}", idx + 1);
        }
    }

    pub fn allowed_evidence_ids(&self) -> Vec<String> {
        self.items
            .iter()
            .map(|i| i.evidence_id.clone())
            .filter(|id| !id.is_empty())
            .collect()
    }

    pub fn event_ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self
            .items
            .iter()
            .flat_map(|i| i.event_ids.iter().copied())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        ids
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GenerationInfo {
    pub mode: String,
    pub model: String,
    pub cache_hit: bool,
    pub token_budget: String,
    pub max_tokens: usize,
    pub prompt_version: String,
    pub schema_version: String,
    pub cache_key: String,
    pub fallback_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactEvidenceDocument {
    pub evidence: EvidenceBundle,
    #[serde(default = "empty_redaction_report")]
    pub redaction: RedactionReport,
    pub generation: GenerationInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactEvidenceLink {
    pub id: i64,
    pub artifact_id: i64,
    pub project_id: Option<i64>,
    pub session_id: Option<String>,
    pub event_id: Option<i64>,
    pub evidence_kind: String,
    pub evidence_id: Option<String>,
    pub created_at: String,
}

pub fn empty_redaction_report() -> RedactionReport {
    RedactionReport {
        redaction_version: REDACTION_VERSION.to_string(),
        total_replacements: 0,
        counts: BTreeMap::new(),
        placeholder_count: 0,
        high_risk_replacements: 0,
        risk_level: "low".to_string(),
        blocked_for_automatic: false,
        block_reasons: Vec::new(),
    }
}

pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

pub fn estimate_tokens(chars: usize) -> usize {
    chars.div_ceil(4)
}

pub fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    text.chars().take(max_chars).collect()
}

pub fn project_scope_clause(alias: &str, has_identity: bool) -> String {
    if has_identity {
        format!(
            "({alias}.project_id = ?1 OR {alias}.project_id IN (SELECT project_id FROM project_identity WHERE canonical_project_id = ?1))"
        )
    } else {
        format!("{alias}.project_id = ?1")
    }
}

pub fn resolve_project(conn: &Connection, project_id: i64) -> Result<ProjectInfo> {
    let has_identity = crate::adapters::table_exists(conn, "project_identity")?;
    let canonical_id: Option<i64> = if has_identity {
        conn.query_row(
            "SELECT canonical_project_id FROM project_identity WHERE project_id = ?1",
            params![project_id],
            |r| r.get(0),
        )
        .optional()?
    } else {
        None
    };
    let canonical_id = canonical_id.unwrap_or(project_id);
    type ProjectRow = (
        i64,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        i64,
        i64,
    );
    let row: Option<ProjectRow> = conn
        .query_row(
            "SELECT id, name, root_path, git_remote, primary_language, manifests_json,
                    has_agents_md, has_claude_md
             FROM projects WHERE id = ?1",
            params![canonical_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            },
        )
        .optional()?;
    let Some((
        id,
        name,
        root_path,
        git_remote,
        primary_language,
        manifests_json,
        has_agents_md,
        has_claude_md,
    )) = row
    else {
        return Err(anyhow!("project {project_id} not found"));
    };

    let mut manifests: Vec<String> = manifests_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Vec<String>>(raw).ok())
        .unwrap_or_default();
    manifests.retain(|m| !m.trim().is_empty());

    let root = std::path::Path::new(&root_path);
    let root_is_dir = crate::wsl::is_dir(root);
    if manifests.is_empty() && root_is_dir {
        for candidate in [
            "Cargo.toml",
            "package.json",
            "pyproject.toml",
            "requirements.txt",
            "go.mod",
            "pom.xml",
            "build.gradle",
            "Gemfile",
            "composer.json",
            "CMakeLists.txt",
            "Makefile",
            "Dockerfile",
        ] {
            if root.join(candidate).is_file() {
                manifests.push(candidate.to_string());
            }
        }
    }
    manifests.sort();
    manifests.dedup();

    let root_has_agents = root_is_dir && root.join("AGENTS.md").is_file();
    let root_has_claude = root_is_dir && root.join("CLAUDE.md").is_file();

    Ok(ProjectInfo {
        id,
        requested_project_id: project_id,
        name,
        root_path,
        git_remote,
        primary_language,
        manifests,
        has_agents_md: has_agents_md != 0 || root_has_agents,
        has_claude_md: has_claude_md != 0 || root_has_claude,
    })
}

pub fn sensitive_terms_for_project(project: &ProjectInfo) -> Vec<String> {
    let generic = [
        "admin",
        "external",
        "desktop",
        "projects",
        "scratch",
        "test",
        "tests",
        "app",
        "code",
        "src",
        "repo",
        "local",
        "main",
        "tools",
        "python",
        "project",
        "workspace",
        "home",
    ];
    let mut terms = Vec::new();
    let name = project.name.trim();
    if name.chars().count() >= 4 && !generic.contains(&name.to_ascii_lowercase().as_str()) {
        terms.push(name.to_string());
    }
    if let Some(remote) = project.git_remote.as_deref() {
        let remote = remote.trim();
        if !remote.is_empty() {
            terms.push(remote.to_string());
        }
    }
    let basename = project
        .root_path
        .replace('\\', "/")
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string();
    if basename.chars().count() >= 4
        && !generic.contains(&basename.to_ascii_lowercase().as_str())
        && !terms.iter().any(|t| t == &basename)
    {
        terms.push(basename);
    }
    terms
}

pub fn redaction_policy_for_project(
    project: &ProjectInfo,
    allow_high_risk_submission: bool,
) -> RedactionPolicy {
    RedactionPolicy {
        sensitive_terms: sensitive_terms_for_project(project),
        redact_all_urls: true,
        allow_high_risk_submission,
    }
}

pub fn redact_evidence_bundle(
    project: &ProjectInfo,
    bundle: &EvidenceBundle,
    allow_high_risk_submission: bool,
) -> Result<(EvidenceBundle, RedactionReport)> {
    let mut redactor = Redactor::new(redaction_policy_for_project(
        project,
        allow_high_risk_submission,
    ));
    let mut value = serde_json::to_value(bundle)?;
    redactor.redact_json(&mut value);
    let redacted: EvidenceBundle = serde_json::from_value(value)?;
    Ok((redacted, redactor.report()))
}

pub fn hash_redacted_evidence(bundle: &EvidenceBundle) -> String {
    sha256_hex(&serde_json::to_string(bundle).unwrap_or_default())
}

pub fn ensure_optimizer_tables(conn: &Connection) -> Result<()> {
    if !crate::adapters::table_exists(conn, "generated_artifacts")?
        || !crate::adapters::table_exists(conn, "artifact_evidence_links")?
    {
        return Err(anyhow!(
            "optimizer tables are missing; apply migration 006_optimizer_artifacts.sql"
        ));
    }
    Ok(())
}
