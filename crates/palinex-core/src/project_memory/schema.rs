//! Durable project memory schema, enums, and row helpers.

use anyhow::{Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const PROJECT_MEMORY_MIGRATION: &str = include_str!("../../migrations/012_project_memory.sql");
pub const EXTRACTION_VERSION: i64 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KnowledgeKind {
    BuildCommand,
    TestCommand,
    LintCommand,
    SetupPrerequisite,
    EnvironmentRequirement,
    ArchitecturalConstraint,
    UserPreference,
    TroubleshootingResolution,
    ComponentEntrypoint,
    VerificationRecipe,
}

impl KnowledgeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BuildCommand => "build_command",
            Self::TestCommand => "test_command",
            Self::LintCommand => "lint_command",
            Self::SetupPrerequisite => "setup_prerequisite",
            Self::EnvironmentRequirement => "environment_requirement",
            Self::ArchitecturalConstraint => "architectural_constraint",
            Self::UserPreference => "user_preference",
            Self::TroubleshootingResolution => "troubleshooting_resolution",
            Self::ComponentEntrypoint => "component_entrypoint",
            Self::VerificationRecipe => "verification_recipe",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "build_command" => Some(Self::BuildCommand),
            "test_command" => Some(Self::TestCommand),
            "lint_command" => Some(Self::LintCommand),
            "setup_prerequisite" => Some(Self::SetupPrerequisite),
            "environment_requirement" => Some(Self::EnvironmentRequirement),
            "architectural_constraint" => Some(Self::ArchitecturalConstraint),
            "user_preference" => Some(Self::UserPreference),
            "troubleshooting_resolution" => Some(Self::TroubleshootingResolution),
            "component_entrypoint" => Some(Self::ComponentEntrypoint),
            "verification_recipe" => Some(Self::VerificationRecipe),
            _ => None,
        }
    }

    pub fn is_command_recipe(self) -> bool {
        matches!(
            self,
            Self::BuildCommand
                | Self::TestCommand
                | Self::LintCommand
                | Self::VerificationRecipe
                | Self::SetupPrerequisite
                | Self::EnvironmentRequirement
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

impl Confidence {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::High => "high",
            Self::Medium => "medium",
            Self::Low => "low",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "high" => Some(Self::High),
            "medium" => Some(Self::Medium),
            "low" => Some(Self::Low),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FreshnessState {
    Confirmed,
    Observed,
    Uncertain,
    Stale,
    Superseded,
    Rejected,
}

impl FreshnessState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Confirmed => "confirmed",
            Self::Observed => "observed",
            Self::Uncertain => "uncertain",
            Self::Stale => "stale",
            Self::Superseded => "superseded",
            Self::Rejected => "rejected",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "confirmed" => Some(Self::Confirmed),
            "observed" => Some(Self::Observed),
            "uncertain" => Some(Self::Uncertain),
            "stale" => Some(Self::Stale),
            "superseded" => Some(Self::Superseded),
            "rejected" => Some(Self::Rejected),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserConfirmationState {
    None,
    Confirmed,
    Rejected,
}

impl UserConfirmationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Confirmed => "confirmed",
            Self::Rejected => "rejected",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "none" => Some(Self::None),
            "confirmed" => Some(Self::Confirmed),
            "rejected" => Some(Self::Rejected),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvironmentScope {
    Project,
    Windows,
    Macos,
    Linux,
    MachineLocal,
}

impl EnvironmentScope {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Project => "project",
            Self::Windows => "windows",
            Self::Macos => "macos",
            Self::Linux => "linux",
            Self::MachineLocal => "machine_local",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "project" => Some(Self::Project),
            "windows" => Some(Self::Windows),
            "macos" => Some(Self::Macos),
            "linux" => Some(Self::Linux),
            "machine_local" => Some(Self::MachineLocal),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandOutcome {
    ConfirmedSuccess,
    ConfirmedFailure,
    OutcomeUnavailable,
}

impl CommandOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ConfirmedSuccess => "confirmed_success",
            Self::ConfirmedFailure => "confirmed_failure",
            Self::OutcomeUnavailable => "outcome_unavailable",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct KnowledgeRecord {
    pub id: i64,
    pub canonical_project_id: i64,
    pub knowledge_key: String,
    pub kind: KnowledgeKind,
    pub normalized_content: String,
    pub display_content: String,
    pub evidence_count: i64,
    pub distinct_session_count: i64,
    pub first_observed_at: Option<String>,
    pub last_observed_at: Option<String>,
    pub last_confirmed_at: Option<String>,
    pub confidence: Confidence,
    pub freshness_state: FreshnessState,
    pub user_confirmation_state: UserConfirmationState,
    pub superseded_by: Option<String>,
    pub extraction_version: i64,
    pub relevant_paths: Vec<String>,
    pub environment_scope: EnvironmentScope,
    pub evidence_hash: String,
    pub created_at: String,
    pub updated_at: String,
    #[serde(default)]
    pub evidence_refs: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryRefreshSummary {
    pub project_id: i64,
    pub canonical_project_id: i64,
    pub sessions_scanned: usize,
    pub sessions_processed: usize,
    pub sessions_skipped: usize,
    pub evidence_added: usize,
    pub knowledge_created: usize,
    pub knowledge_updated: usize,
    pub knowledge_superseded: usize,
    pub knowledge_stale: usize,
    pub processed_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposedInstructionBlock {
    pub project_id: i64,
    pub canonical_project_id: i64,
    pub generated_at: String,
    pub persistent_project_markdown: String,
    pub machine_local_prerequisites: String,
    pub temporary_session_notes: String,
    pub evidence_refs: Vec<String>,
}

pub fn ensure_project_memory_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(PROJECT_MEMORY_MIGRATION)
        .context("failed to apply project memory schema (012_project_memory.sql)")
}

pub fn canonical_project_id(conn: &Connection, project_id: i64) -> Result<i64> {
    if crate::adapters::table_exists(conn, "project_identity")? {
        let mapped: Option<i64> = conn
            .query_row(
                "SELECT canonical_project_id FROM project_identity WHERE project_id = ?1",
                params![project_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(cid) = mapped {
            return Ok(cid);
        }
    }
    Ok(project_id)
}

pub fn session_scope_clause(alias: &str, has_identity: bool) -> String {
    if has_identity {
        format!(
            "({alias}.project_id = ?1 OR {alias}.project_id IN (SELECT project_id FROM project_identity WHERE canonical_project_id = ?1))"
        )
    } else {
        format!("{alias}.project_id = ?1")
    }
}

pub fn table_columns_set(conn: &Connection, table: &str) -> Result<BTreeSet<String>> {
    if !crate::adapters::table_exists(conn, table)? {
        return Ok(BTreeSet::new());
    }
    Ok(crate::adapters::table_columns(conn, table)?
        .into_iter()
        .collect())
}

const RECORD_COLUMNS: &str = "id, canonical_project_id, knowledge_key, kind, normalized_content,
    display_content, evidence_count, distinct_session_count, first_observed_at,
    last_observed_at, last_confirmed_at, confidence, freshness_state,
    user_confirmation_state, superseded_by, extraction_version, relevant_paths_json,
    environment_scope, evidence_hash, created_at, updated_at";

fn map_record_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<KnowledgeRecord> {
    let kind_raw: String = row.get(3)?;
    let confidence_raw: String = row.get(11)?;
    let freshness_raw: String = row.get(12)?;
    let user_raw: String = row.get(13)?;
    let paths_raw: String = row.get(16)?;
    let env_raw: String = row.get(17)?;
    let relevant_paths: Vec<String> = serde_json::from_str(&paths_raw).unwrap_or_default();
    Ok(KnowledgeRecord {
        id: row.get(0)?,
        canonical_project_id: row.get(1)?,
        knowledge_key: row.get(2)?,
        kind: KnowledgeKind::parse(&kind_raw).unwrap_or(KnowledgeKind::VerificationRecipe),
        normalized_content: row.get(4)?,
        display_content: row.get(5)?,
        evidence_count: row.get(6)?,
        distinct_session_count: row.get(7)?,
        first_observed_at: row.get(8)?,
        last_observed_at: row.get(9)?,
        last_confirmed_at: row.get(10)?,
        confidence: Confidence::parse(&confidence_raw).unwrap_or(Confidence::Low),
        freshness_state: FreshnessState::parse(&freshness_raw).unwrap_or(FreshnessState::Observed),
        user_confirmation_state: UserConfirmationState::parse(&user_raw)
            .unwrap_or(UserConfirmationState::None),
        superseded_by: row.get(14)?,
        extraction_version: row.get(15)?,
        relevant_paths,
        environment_scope: EnvironmentScope::parse(&env_raw).unwrap_or(EnvironmentScope::Project),
        evidence_hash: row.get(18)?,
        created_at: row.get(19)?,
        updated_at: row.get(20)?,
        evidence_refs: Vec::new(),
    })
}

pub fn load_evidence_refs(conn: &Connection, memory_id: i64, limit: usize) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT event_id, session_id FROM project_memory_evidence
         WHERE memory_id = ?1 ORDER BY id ASC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![memory_id, limit as i64], |r| {
        Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<String>>(1)?))
    })?;
    let mut refs: Vec<String> = Vec::new();
    let mut sessions: Vec<String> = Vec::new();
    for row in rows {
        let (event_id, session_id) = row?;
        if let Some(eid) = event_id {
            let r = format!("event:{eid}");
            if !refs.contains(&r) {
                refs.push(r);
            }
        }
        if let Some(sid) = session_id {
            if !sid.trim().is_empty() && !sessions.contains(&sid) {
                sessions.push(sid);
            }
        }
    }
    for sid in sessions {
        let r = format!("session:{sid}");
        if !refs.contains(&r) {
            refs.push(r);
        }
    }
    Ok(refs)
}

pub fn attach_evidence_refs(conn: &Connection, records: &mut [KnowledgeRecord]) -> Result<()> {
    for record in records.iter_mut() {
        record.evidence_refs = load_evidence_refs(conn, record.id, 12)?;
    }
    Ok(())
}

pub fn load_records_for_project(
    conn: &Connection,
    canonical_project_id: i64,
    include_stale: bool,
) -> Result<Vec<KnowledgeRecord>> {
    let visible = crate::sources::visible_memory_condition(conn, "project_memory");
    let sql = if include_stale {
        format!(
            "SELECT {RECORD_COLUMNS} FROM project_memory
             WHERE canonical_project_id = ?1 AND {visible}
             ORDER BY kind ASC, last_observed_at DESC, id ASC"
        )
    } else {
        format!(
            "SELECT {RECORD_COLUMNS} FROM project_memory
             WHERE canonical_project_id = ?1 AND {visible}
               AND freshness_state NOT IN ('stale', 'superseded', 'rejected')
             ORDER BY kind ASC, last_observed_at DESC, id ASC"
        )
    };
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![canonical_project_id], map_record_row)?;
    let mut records = Vec::new();
    for row in rows {
        records.push(row?);
    }
    attach_evidence_refs(conn, &mut records)?;
    Ok(records)
}

pub fn load_all_records(
    conn: &Connection,
    canonical_project_id: i64,
) -> Result<Vec<KnowledgeRecord>> {
    let sql = format!(
        "SELECT {RECORD_COLUMNS} FROM project_memory
         WHERE canonical_project_id = ?1
         ORDER BY kind ASC, last_observed_at DESC, id ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![canonical_project_id], map_record_row)?;
    let mut records = Vec::new();
    for row in rows {
        records.push(row?);
    }
    attach_evidence_refs(conn, &mut records)?;
    Ok(records)
}

pub fn load_record_by_id(conn: &Connection, memory_id: i64) -> Result<Option<KnowledgeRecord>> {
    let sql = format!("SELECT {RECORD_COLUMNS} FROM project_memory WHERE id = ?1");
    let mut record = conn
        .query_row(&sql, params![memory_id], map_record_row)
        .optional()?;
    if let Some(ref mut rec) = record {
        rec.evidence_refs = load_evidence_refs(conn, rec.id, 12)?;
    }
    Ok(record)
}

pub fn load_record_by_key(
    conn: &Connection,
    canonical_project_id: i64,
    knowledge_key: &str,
) -> Result<Option<KnowledgeRecord>> {
    let sql = format!(
        "SELECT {RECORD_COLUMNS} FROM project_memory
         WHERE canonical_project_id = ?1 AND knowledge_key = ?2"
    );
    conn.query_row(
        &sql,
        params![canonical_project_id, knowledge_key],
        map_record_row,
    )
    .optional()
    .map_err(Into::into)
}

pub fn now_rfc3339() -> String {
    chrono::Utc::now().to_rfc3339()
}

pub fn sha256_hex(input: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{:02x}", byte);
    }
    out
}

pub fn knowledge_key_for(kind: KnowledgeKind, normalized_content: &str) -> String {
    format!("{}:{}", kind.as_str(), sha256_hex(normalized_content))
}

/// Detect drive-letter, UNC, home-relative, and common Unix absolute paths.
pub fn contains_absolute_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    let lower = text.to_ascii_lowercase();
    let unix_prefixes = [
        "/users/",
        "/home/",
        "/root/",
        "/var/",
        "/tmp/",
        "/opt/",
        "/etc/",
        "/mnt/",
        "/private/",
        "/volumes/",
        "/workspace/",
        "/srv/",
    ];
    for i in 0..bytes.len() {
        let boundary = i == 0 || {
            let prev = bytes[i - 1];
            !(prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'.' | b'-'))
        };
        if !boundary {
            continue;
        }
        if bytes[i].is_ascii_alphabetic()
            && i + 2 < bytes.len()
            && bytes[i + 1] == b':'
            && matches!(bytes[i + 2], b'\\' | b'/')
        {
            return true;
        }
        if i + 1 < bytes.len() && bytes[i] == b'\\' && bytes[i + 1] == b'\\' {
            return true;
        }
        if bytes[i] == b'~' && i + 1 < bytes.len() && matches!(bytes[i + 1], b'/' | b'\\') {
            return true;
        }
        if bytes[i] == b'/' {
            let rest = &lower[i..];
            if unix_prefixes.iter().any(|p| rest.starts_with(p)) {
                return true;
            }
        }
    }
    false
}

pub fn is_absolute_or_machine_path(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with('/') || trimmed.starts_with('\\') || trimmed.starts_with('~') {
        return true;
    }
    let bytes = trimmed.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\')
}
