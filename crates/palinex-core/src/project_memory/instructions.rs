//! Evidence-backed instruction proposals. This module never writes project
//! files; it returns reviewable blocks for the existing optimizer/apply flow.

use anyhow::Result;
use rusqlite::{params, Connection};
use std::collections::BTreeSet;
use std::path::Path;

use crate::redaction::{RedactionPolicy, Redactor};

use super::extractor::LocalMemoryRedactor;
use super::schema::{
    canonical_project_id, contains_absolute_path, load_all_records, now_rfc3339, EnvironmentScope,
    FreshnessState, KnowledgeKind, KnowledgeRecord, ProposedInstructionBlock,
};

fn replace_redacted_placeholders(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(pos) = rest.find("[REDACTED_") {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        if let Some(close) = after.find(']') {
            out.push_str("<redacted>");
            rest = &after[close + 1..];
        } else {
            out.push_str(after);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

fn replace_absolute_paths_for_shared(text: &str) -> String {
    let bytes = text.as_bytes();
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
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < text.len() {
        let b = bytes[i];
        let boundary = i == 0 || {
            let prev = bytes[i - 1];
            !(prev.is_ascii_alphanumeric() || matches!(prev, b'_' | b'.' | b'-'))
        };
        let mut path_start = false;
        if boundary {
            if b.is_ascii_alphabetic()
                && i + 2 < bytes.len()
                && bytes[i + 1] == b':'
                && matches!(bytes[i + 2], b'\\' | b'/')
            {
                path_start = true;
            } else if b == b'\\' && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                path_start = true;
            } else if b == b'~' && i + 1 < bytes.len() && matches!(bytes[i + 1], b'/' | b'\\') {
                path_start = true;
            } else if b == b'/' {
                let rest = text[i..].to_ascii_lowercase();
                if unix_prefix_match(&rest, &unix_prefixes) {
                    path_start = true;
                }
            }
        }
        if path_start {
            out.push_str("<machine-local path>");
            let mut j = i;
            while j < text.len() {
                let c = text[j..].chars().next().unwrap_or(' ');
                if matches!(
                    c,
                    ';' | '&' | '|' | '>' | '<' | ')' | ']' | '}' | ',' | '\n' | '\r' | '"' | '\''
                ) {
                    break;
                }
                j += c.len_utf8();
            }
            i = j.max(i + 1);
            continue;
        }
        let ch = text[i..].chars().next().unwrap_or(' ');
        if ch == '\0' {
            break;
        }
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn unix_prefix_match(lower: &str, prefixes: &[&str]) -> bool {
    prefixes.iter().any(|p| lower.starts_with(p))
}

fn sanitize_shared_text(text: &str) -> Option<String> {
    let precleaned = replace_absolute_paths_for_shared(text);
    let mut redactor = Redactor::new(RedactionPolicy::default());
    let redacted = redactor.redact(&precleaned);
    let report = redactor.report();
    if report.high_risk_replacements > 0 {
        return None;
    }
    let cleaned = replace_redacted_placeholders(&redacted);
    if contains_absolute_path(&cleaned) {
        return None;
    }
    Some(cleaned)
}

fn is_machine_local_record(record: &KnowledgeRecord) -> bool {
    record.environment_scope != EnvironmentScope::Project
        || contains_absolute_path(&record.display_content)
        || contains_absolute_path(&record.normalized_content)
}

fn is_failed_approach(record: &KnowledgeRecord) -> bool {
    record.kind == KnowledgeKind::TroubleshootingResolution
        && record.normalized_content.starts_with("failed_approach:")
}

/// Strip machine-local prerequisite segments (absolute paths, `vcvars*`,
/// `.bat`/`.cmd` launchers, environment activation) from a compound command
/// before it can enter shared instructions. Returns `None` when no shared
/// segment remains.
fn strip_machine_local_segments(text: &str) -> Option<String> {
    let mut kept: Vec<String> = Vec::new();
    for segment in text.split("&&") {
        let segment = segment.trim();
        if segment.is_empty() {
            continue;
        }
        let lower = segment.to_ascii_lowercase();
        let machine_local = contains_absolute_path(segment)
            || lower.contains("vcvars")
            || lower.contains(".bat")
            || lower.contains(".cmd")
            || lower.contains("activate");
        if !machine_local {
            kept.push(segment.to_string());
        }
    }
    if kept.is_empty() {
        None
    } else {
        Some(kept.join(" && "))
    }
}

fn section_for_kind(kind: KnowledgeKind) -> &'static str {
    match kind {
        KnowledgeKind::BuildCommand
        | KnowledgeKind::TestCommand
        | KnowledgeKind::LintCommand
        | KnowledgeKind::VerificationRecipe => "Commands and verification",
        KnowledgeKind::SetupPrerequisite | KnowledgeKind::EnvironmentRequirement => {
            "Setup prerequisites"
        }
        KnowledgeKind::ArchitecturalConstraint | KnowledgeKind::UserPreference => {
            "Constraints and preferences"
        }
        KnowledgeKind::TroubleshootingResolution => "Troubleshooting",
        KnowledgeKind::ComponentEntrypoint => "Component entrypoints",
    }
}

fn collect_evidence_refs(conn: &Connection, canonical_project_id: i64) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT e.event_id, e.session_id
         FROM project_memory_evidence e
         JOIN project_memory m ON m.id = e.memory_id
         WHERE m.canonical_project_id = ?1
         ORDER BY e.id ASC
         LIMIT 400",
    )?;
    let rows = stmt.query_map(params![canonical_project_id], |r| {
        Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<String>>(1)?))
    })?;
    let mut refs: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut sessions: Vec<String> = Vec::new();
    for row in rows {
        let (event_id, session_id) = row?;
        if let Some(eid) = event_id {
            let r = format!("event:{eid}");
            if seen.insert(r.clone()) {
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
        if seen.insert(r.clone()) {
            refs.push(r);
        }
    }
    refs.truncate(100);
    Ok(refs)
}

pub fn build_proposed_instruction_block(
    conn: &Connection,
    project_id: i64,
    project_root: Option<&Path>,
) -> Result<ProposedInstructionBlock> {
    let canonical = canonical_project_id(conn, project_id)?;
    let records = load_all_records(conn, canonical)?;
    let generated_at = now_rfc3339();
    let root_string = project_root
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut local_redactor = LocalMemoryRedactor::new(&root_string);

    let mut persistent_sections: Vec<(&'static str, Vec<String>)> = Vec::new();
    let section_names = [
        "Commands and verification",
        "Setup prerequisites",
        "Constraints and preferences",
        "Troubleshooting",
        "Component entrypoints",
    ];
    for name in section_names {
        persistent_sections.push((name, Vec::new()));
    }
    let mut machine_lines: Vec<String> = Vec::new();
    let mut temporary_lines: Vec<String> = Vec::new();
    let mut has_machine_prerequisite = false;

    for record in &records {
        if record.freshness_state == FreshnessState::Rejected
            || record.freshness_state == FreshnessState::Superseded
        {
            continue;
        }
        let machine_local = is_machine_local_record(record);
        let failed_approach = is_failed_approach(record);
        if machine_local {
            let display = local_redactor.redact(&record.display_content);
            let line = format!(
                "- [{}] {}: {} ({}; evidence: {} observation(s), {} session(s))",
                record.environment_scope.as_str(),
                record.kind.as_str(),
                display,
                record.freshness_state.as_str(),
                record.evidence_count,
                record.distinct_session_count
            );
            if !machine_lines.iter().any(|existing| existing == &line) {
                machine_lines.push(line);
            }
            if matches!(
                record.kind,
                KnowledgeKind::EnvironmentRequirement | KnowledgeKind::SetupPrerequisite
            ) {
                has_machine_prerequisite = true;
            }
        }

        if record.freshness_state == FreshnessState::Confirmed && !failed_approach {
            let section = section_for_kind(record.kind);
            if machine_local
                && matches!(
                    record.kind,
                    KnowledgeKind::EnvironmentRequirement | KnowledgeKind::SetupPrerequisite
                )
            {
                // Machine-specific setup stays out of shared instructions.
            } else {
                let shared_display = if machine_local && record.kind.is_command_recipe() {
                    match strip_machine_local_segments(&record.display_content) {
                        Some(text) => text,
                        None => String::new(),
                    }
                } else {
                    record.display_content.clone()
                };
                if let Some(display) = sanitize_shared_text(&shared_display) {
                    let line = format!(
                        "- {} (evidence: {} observation(s), {} session(s))",
                        display, record.evidence_count, record.distinct_session_count
                    );
                    if let Some((_, lines)) = persistent_sections
                        .iter_mut()
                        .find(|(name, _)| *name == section)
                    {
                        if !lines.iter().any(|existing| existing == &line) {
                            lines.push(line);
                        }
                    }
                }
            }
        }

        if record.freshness_state == FreshnessState::Observed
            || record.freshness_state == FreshnessState::Uncertain
            || record.freshness_state == FreshnessState::Stale
            || failed_approach
        {
            let display = local_redactor.redact(&record.display_content);
            let line = format!(
                "- [{}] {}: {} (evidence: {} observation(s))",
                record.freshness_state.as_str(),
                record.kind.as_str(),
                display,
                record.evidence_count
            );
            if !temporary_lines.iter().any(|existing| existing == &line) {
                temporary_lines.push(line);
            }
        }
    }

    let mut persistent = String::new();
    let any_persistent = persistent_sections
        .iter()
        .any(|(_, lines)| !lines.is_empty());
    if any_persistent || has_machine_prerequisite {
        persistent.push_str("# Proposed project knowledge\n");
    }
    if has_machine_prerequisite {
        persistent.push_str(
            "- Some commands require machine-local environment prerequisites (kept out of shared instructions).\n",
        );
    }
    for (name, lines) in &persistent_sections {
        if lines.is_empty() {
            continue;
        }
        persistent.push_str(&format!("\n## {}\n", name));
        for line in lines {
            persistent.push_str(line);
            persistent.push('\n');
        }
    }
    if contains_absolute_path(&persistent) {
        // Defensive final guard: never return a shared block with an absolute path.
        let safe_lines: Vec<String> = persistent
            .lines()
            .filter(|line| !contains_absolute_path(line))
            .map(str::to_string)
            .collect();
        persistent = safe_lines.join("\n");
        if !persistent.is_empty() {
            persistent.push('\n');
        }
    }

    let mut machine_local_prerequisites = String::new();
    if !machine_lines.is_empty() {
        machine_local_prerequisites
            .push_str("# Machine-local prerequisites (do not copy into shared AGENTS.md)\n");
        for line in &machine_lines {
            machine_local_prerequisites.push_str(line);
            machine_local_prerequisites.push('\n');
        }
    }

    let mut temporary_session_notes = String::new();
    if !temporary_lines.is_empty() {
        temporary_session_notes.push_str("# Temporary session notes\n");
        for line in &temporary_lines {
            temporary_session_notes.push_str(line);
            temporary_session_notes.push('\n');
        }
    }

    let evidence_refs = collect_evidence_refs(conn, canonical)?;
    Ok(ProposedInstructionBlock {
        project_id,
        canonical_project_id: canonical,
        generated_at,
        persistent_project_markdown: persistent,
        machine_local_prerequisites,
        temporary_session_notes,
        evidence_refs,
    })
}
