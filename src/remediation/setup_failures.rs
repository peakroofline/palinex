use anyhow::Result;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

use crate::remediation::schema::{
    build_config_suggestion, is_known_palinex_config_key, push_unique, Candidate, Confidence,
    RecommendationCategory, RecommendationState,
};
use crate::remediation::{
    build_event_refs, candidate_id, canonical_project_id, count_events_after, load_events_scoped,
    load_identity_map, load_tool_uses, normalize_command, observation_period, parse_ts,
    table_columns_set, truncate_chars, update_observation_bounds,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryRecipe {
    pub source: String,
    pub description: String,
    pub command: Option<String>,
    pub verification_command: Option<String>,
    pub conditions: Vec<String>,
    pub confirmed: bool,
    pub successful_observations: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetupFailureFinding {
    pub failure_signature: String,
    pub project_id: Option<i64>,
    pub occurrence_count: i64,
    pub supporting_sessions: Vec<String>,
    pub projects: Vec<i64>,
    pub sources: Vec<String>,
    pub models: Vec<String>,
    pub observed_conditions: Vec<String>,
    pub recovery_recipe: Option<RecoveryRecipe>,
    pub suggested_verification_command: Option<String>,
    pub evidence_refs: Vec<String>,
    pub observation_period: Option<String>,
    pub first_observed_at: Option<String>,
    pub last_observed_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationFrictionFinding {
    pub project_id: Option<i64>,
    pub command: String,
    pub command_key: String,
    pub failure_count: i64,
    pub success_count: i64,
    pub failure_rate: f64,
    pub supporting_sessions: Vec<String>,
    pub evidence_refs: Vec<String>,
    pub observation_period: Option<String>,
    pub first_observed_at: Option<String>,
    pub last_observed_at: Option<String>,
}

/// Classify a tool error into a stable setup/troubleshooting failure signature.
pub(crate) fn classify_setup_failure_signature(content: &str) -> Option<&'static str> {
    let lower = content.to_ascii_lowercase();
    if lower.contains("command not found")
        || lower.contains("not recognized as the name")
        || lower.contains("is not recognized as an internal")
    {
        Some("command not found")
    } else if lower.contains("no module named")
        || lower.contains("modulenotfounderror")
        || lower.contains("cannot find module")
        || lower.contains("missing dependency")
        || lower.contains("missing dependencies")
    {
        Some("No module named / missing dependency")
    } else if lower.contains("enoent") || lower.contains("no such file or directory") {
        Some("ENOENT")
    } else if lower.contains("permission denied")
        || lower.contains("eacces")
        || lower.contains("access is denied")
    {
        Some("permission denied")
    } else {
        None
    }
}

fn is_verification_command(command: &str) -> bool {
    let lower = command.to_ascii_lowercase();
    [
        "cargo test",
        "cargo build",
        "cargo clippy",
        "cargo check",
        "npm test",
        "npm run test",
        "npm run build",
        "pnpm test",
        "yarn test",
        "pytest",
        "go test",
        "dotnet test",
        "mvn test",
        "gradle test",
        "make test",
        "ctest",
        "rspec",
        "jest",
        "vitest",
        "tsc",
        "eslint",
        "ruff",
        "mypy",
        "flake8",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

// ---------------------------------------------------------------------------
// project_memory confirmed recipes (read-only, schema-flexible)
// ---------------------------------------------------------------------------

struct MemoryRecipe {
    id: i64,
    project_id: Option<i64>,
    description: String,
    command: Option<String>,
    verification_command: Option<String>,
    failure_signature: Option<String>,
    conditions: Vec<String>,
    confirmed: bool,
    updated_at: String,
    config_key: Option<String>,
    config_value: Option<String>,
}

fn first_col(cols: &BTreeSet<String>, names: &[&str]) -> Option<String> {
    names
        .iter()
        .find(|name| cols.contains(**name))
        .map(|name| (*name).to_string())
}

fn text_col_expr(cols: &BTreeSet<String>, names: &[&str], fallback: &str) -> String {
    match first_col(cols, names) {
        Some(col) => format!("COALESCE(CAST({col} AS TEXT), '')"),
        None => fallback.to_string(),
    }
}

fn json_value_string(value: &Value, keys: &[&str]) -> Option<String> {
    let obj = value.as_object()?;
    for key in keys {
        match obj.get(*key) {
            Some(Value::String(s)) if !s.trim().is_empty() => {
                return Some(s.trim().to_string());
            }
            Some(Value::Bool(b)) => return Some(b.to_string()),
            Some(Value::Number(n)) => return Some(n.to_string()),
            _ => {}
        }
    }
    None
}

fn json_conditions(value: &Value) -> Vec<String> {
    let Some(obj) = value.as_object() else {
        return Vec::new();
    };
    for key in ["conditions", "environment", "context", "scope"] {
        match obj.get(key) {
            Some(Value::Array(items)) => {
                return items
                    .iter()
                    .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            Some(Value::String(s)) if !s.trim().is_empty() => {
                return split_conditions(s);
            }
            _ => {}
        }
    }
    Vec::new()
}

fn split_conditions(raw: &str) -> Vec<String> {
    raw.split([';', ',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

fn memory_type_is_relevant(memory_type: &str) -> bool {
    let lower = memory_type.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    [
        "setup",
        "troubleshoot",
        "recovery",
        "environment",
        "dependency",
        "fix",
        "recipe",
        "error",
        "failure",
        "tool",
        "workflow",
        "memory",
        // Migration 012 `kind` values (build_command, test_command,
        // verification_recipe, setup_prerequisite, environment_requirement,
        // architectural_constraint, user_preference, troubleshooting_resolution,
        // component_entrypoint).
        "build",
        "test",
        "lint",
        "command",
        "verification",
        "prerequisite",
        "requirement",
        "constraint",
        "preference",
        "entrypoint",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
}

fn load_memory_recipes(conn: &Connection) -> Result<Vec<MemoryRecipe>> {
    if !crate::adapters::table_exists(conn, "project_memory")? {
        return Ok(Vec::new());
    }
    let cols = table_columns_set(conn, "project_memory")?;
    if cols.is_empty() {
        return Ok(Vec::new());
    }
    let identity = load_identity_map(conn)?;
    let id_expr = if cols.contains("id") { "id" } else { "rowid" };
    // Migration 012 stores the canonical project id in
    // `canonical_project_id`; legacy shapes use `project_id`.
    let project_expr = match first_col(&cols, &["canonical_project_id", "project_id"]) {
        Some(col) => col,
        None => "NULL".to_string(),
    };
    let type_expr = text_col_expr(&cols, &["kind", "category", "memory_type", "type"], "''");
    let title_expr = text_col_expr(&cols, &["title", "name", "label"], "''");
    let content_expr = text_col_expr(
        &cols,
        &[
            // Migration 012 content columns come first.
            "display_content",
            "normalized_content",
            "content",
            "body",
            "summary",
            "description",
            "text",
            "value",
            "notes",
            "details",
        ],
        "''",
    );
    let command_expr = text_col_expr(
        &cols,
        &[
            "command",
            "setup_command",
            "fix_command",
            "recovery_command",
            "resolution_command",
            "solution_command",
            "recipe",
            "recipe_text",
            "setup_recipe",
        ],
        "''",
    );
    let verify_expr = text_col_expr(
        &cols,
        &[
            "verification_command",
            "verify_command",
            "check_command",
            "validation_command",
            "verification",
            "verify",
        ],
        "''",
    );
    let sig_expr = text_col_expr(
        &cols,
        &[
            "failure_signature",
            "signature",
            "error_signature",
            "failure_kind",
        ],
        "''",
    );
    let status_expr = {
        let status_cols: Vec<String> = [
            "freshness_state",
            "user_confirmation_state",
            "status",
            "state",
        ]
        .iter()
        .filter(|name| cols.contains(**name))
        .map(|name| (*name).to_string())
        .collect();
        if status_cols.is_empty() {
            "''".to_string()
        } else {
            let parts: Vec<String> = status_cols
                .iter()
                .map(|col| format!("NULLIF(TRIM(CAST({col} AS TEXT)), '')"))
                .collect();
            format!("COALESCE({})", parts.join(", "))
        }
    };
    let conditions_expr = text_col_expr(
        &cols,
        &[
            "conditions",
            "conditions_json",
            "environment",
            "context",
            "scope",
        ],
        "''",
    );
    let created_expr = text_col_expr(&cols, &["created_at", "observed_at", "timestamp"], "''");
    let updated_expr = text_col_expr(&cols, &["updated_at"], &created_expr);
    let recipe_json_expr = text_col_expr(
        &cols,
        &[
            "recipe_json",
            "metadata_json",
            "payload_json",
            "details_json",
            "config_json",
        ],
        "''",
    );
    let config_key_expr = text_col_expr(&cols, &["config_key", "setting_key"], "''");
    let config_value_expr = text_col_expr(
        &cols,
        &["config_value", "setting_value", "proposed_value"],
        "''",
    );
    let confirm_cols: Vec<String> = [
        "user_confirmation_state",
        "freshness_state",
        "confirmed",
        "is_confirmed",
        "verified",
        "is_verified",
    ]
    .iter()
    .filter(|name| cols.contains(**name))
    .map(|name| (*name).to_string())
    .collect();
    let confirmed_expr = if confirm_cols.is_empty() {
        "NULL".to_string()
    } else {
        let checks: Vec<String> = confirm_cols
            .iter()
            .map(|col| {
                format!(
                    "LOWER(TRIM(CAST({col} AS TEXT))) IN ('1','true','yes','confirmed','verified')"
                )
            })
            .collect();
        format!("CASE WHEN ({}) THEN 1 ELSE 0 END", checks.join(" OR "))
    };
    // Migration 012 stores `confidence` as TEXT ('high'|'medium'|'low');
    // legacy shapes may store a numeric score. Read as text and interpret.
    let confidence_expr = if cols.contains("confidence") {
        "COALESCE(CAST(confidence AS TEXT), '')".to_string()
    } else {
        "''".to_string()
    };

    let sql = format!(
        "SELECT {id_expr}, {project_expr}, {type_expr}, {title_expr}, {content_expr},
                {command_expr}, {verify_expr}, {sig_expr}, {status_expr}, {conditions_expr},
                {created_expr}, {updated_expr}, {recipe_json_expr}, {config_key_expr},
                {config_value_expr}, {confirmed_expr}, {confidence_expr}
         FROM project_memory ORDER BY {id_expr} ASC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, Option<i64>>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?,
            r.get::<_, String>(8)?,
            r.get::<_, String>(9)?,
            r.get::<_, String>(10)?,
            r.get::<_, String>(11)?,
            r.get::<_, String>(12)?,
            r.get::<_, String>(13)?,
            r.get::<_, String>(14)?,
            r.get::<_, Option<i64>>(15)?,
            r.get::<_, String>(16)?,
        ))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (
            id,
            project_id,
            memory_type,
            title,
            content,
            command,
            verification_command,
            failure_signature,
            status,
            conditions_raw,
            _created_at,
            updated_at,
            recipe_json,
            config_key,
            config_value,
            confirmed_flag,
            confidence,
        ) = row?;
        if !memory_type_is_relevant(&memory_type) {
            continue;
        }
        let parsed_json = serde_json::from_str::<Value>(recipe_json.trim()).ok();
        let json_confirmed = parsed_json
            .as_ref()
            .and_then(|v| v.get("confirmed"))
            .and_then(|v| v.as_bool());
        let status_lower = status.trim().to_ascii_lowercase();
        // Migration 012 `confidence` is text ('high'|'medium'|'low'); legacy
        // numeric strings are still honored.
        let confidence_confirmed = {
            let c = confidence.trim().to_ascii_lowercase();
            c == "high" || c.parse::<f64>().map(|v| v >= 0.5).unwrap_or(false)
        };
        let confirmed = match json_confirmed {
            Some(false) => false,
            Some(true) => true,
            None => match confirmed_flag {
                Some(flag) => flag != 0,
                None => {
                    if !status_lower.is_empty() {
                        matches!(
                            status_lower.as_str(),
                            "confirmed" | "verified" | "resolved" | "active"
                        )
                    } else if !confidence.trim().is_empty() {
                        confidence_confirmed
                    } else {
                        // No explicit confirmation columns: curated project_memory
                        // rows are treated as confirmed unless marked otherwise.
                        true
                    }
                }
            },
        };
        if !confirmed {
            continue;
        }
        let command = if !command.trim().is_empty() {
            Some(command.trim().to_string())
        } else {
            parsed_json.as_ref().and_then(|v| {
                json_value_string(
                    v,
                    &[
                        "command",
                        "setup_command",
                        "fix_command",
                        "recovery_command",
                        "resolution_command",
                    ],
                )
            })
        };
        let verification_command = if !verification_command.trim().is_empty() {
            Some(verification_command.trim().to_string())
        } else {
            parsed_json.as_ref().and_then(|v| {
                json_value_string(
                    v,
                    &[
                        "verification_command",
                        "verify_command",
                        "check_command",
                        "validation_command",
                    ],
                )
            })
        };
        let failure_signature = if !failure_signature.trim().is_empty() {
            Some(failure_signature.trim().to_string())
        } else {
            parsed_json.as_ref().and_then(|v| {
                json_value_string(
                    v,
                    &[
                        "failure_signature",
                        "signature",
                        "error_signature",
                        "failure_kind",
                    ],
                )
            })
        };
        let config_key = if !config_key.trim().is_empty() {
            Some(config_key.trim().to_string())
        } else {
            parsed_json
                .as_ref()
                .and_then(|v| json_value_string(v, &["config_key", "setting_key"]))
        };
        let config_value = if !config_value.trim().is_empty() {
            Some(config_value.trim().to_string())
        } else {
            parsed_json.as_ref().and_then(|v| {
                json_value_string(v, &["config_value", "setting_value", "proposed_value"])
            })
        };
        let mut conditions = split_conditions(&conditions_raw);
        if let Some(json) = parsed_json.as_ref() {
            for condition in json_conditions(json) {
                if !conditions.contains(&condition) {
                    conditions.push(condition);
                }
            }
        }
        let description = if !title.trim().is_empty() {
            truncate_chars(title.trim(), 200)
        } else if !content.trim().is_empty() {
            truncate_chars(content.trim(), 200)
        } else if let Some(cmd) = command.as_deref() {
            truncate_chars(cmd, 200)
        } else {
            format!("Project memory recipe #{id}")
        };
        let canonical_pid = project_id.map(|p| identity.get(&p).copied().unwrap_or(p));
        out.push(MemoryRecipe {
            id,
            project_id: canonical_pid,
            description,
            command,
            verification_command,
            failure_signature,
            conditions,
            confirmed,
            updated_at: if updated_at.is_empty() {
                _created_at
            } else {
                updated_at
            },
            config_key,
            config_value,
        });
    }
    Ok(out)
}

fn recipe_matches_signature(recipe: &MemoryRecipe, signature: &str) -> bool {
    if let Some(explicit) = recipe.failure_signature.as_deref() {
        if explicit.eq_ignore_ascii_case(signature) {
            return true;
        }
        if classify_setup_failure_signature(explicit).is_some_and(|c| c == signature) {
            return true;
        }
        return false;
    }
    let combined = format!(
        "{} {}",
        recipe.description,
        recipe.command.as_deref().unwrap_or("")
    );
    classify_setup_failure_signature(&combined).is_some_and(|c| c == signature)
}

fn recipe_applies_to_project(recipe: &MemoryRecipe, project_id: Option<i64>) -> bool {
    match recipe.project_id {
        None => true,
        Some(recipe_pid) => project_id == Some(recipe_pid),
    }
}

// ---------------------------------------------------------------------------
// Recurring setup failures from events/tool_calls + project_memory
// ---------------------------------------------------------------------------

struct FailureOccurrence {
    event_id: i64,
    session_id: String,
    project_id: Option<i64>,
    source: String,
    model: Option<String>,
    timestamp: Option<String>,
    command: Option<String>,
    signature: String,
}

struct ObservedRecovery {
    count: i64,
    sessions: BTreeSet<String>,
    conditions: BTreeSet<String>,
}

pub fn analyze_setup_failures(
    conn: &Connection,
    project_id: Option<i64>,
) -> Result<Vec<SetupFailureFinding>> {
    let scope_pid = match project_id {
        Some(pid) => Some(canonical_project_id(conn, pid)?),
        None => None,
    };
    let (events, sessions) = load_events_scoped(conn, scope_pid)?;
    if events.is_empty() {
        return Ok(Vec::new());
    }
    let tool_uses = load_tool_uses(conn, scope_pid)?;
    let memory_recipes = load_memory_recipes(conn)?;

    let mut occurrences: BTreeMap<i64, FailureOccurrence> = BTreeMap::new();
    for ev in &events {
        if ev.event_type != "tool_result" || !ev.is_error {
            continue;
        }
        let Some(signature) = classify_setup_failure_signature(&ev.content) else {
            continue;
        };
        let Some(scope) = sessions.get(&ev.session_id) else {
            continue;
        };
        occurrences.insert(
            ev.id,
            FailureOccurrence {
                event_id: ev.id,
                session_id: ev.session_id.clone(),
                project_id: scope.project_id,
                source: scope.source_name.clone(),
                model: scope.primary_model.clone(),
                timestamp: ev.timestamp.clone(),
                command: None,
                signature: signature.to_string(),
            },
        );
    }
    // Include failures only visible through tool_calls error flags.
    for tu in &tool_uses {
        if !tu.is_error {
            continue;
        }
        let key = tu.result_event_id.unwrap_or(tu.event_id);
        if occurrences.contains_key(&key) {
            continue;
        }
        let content = tu.result_content.as_deref().unwrap_or(&tu.content);
        let Some(signature) = classify_setup_failure_signature(content) else {
            continue;
        };
        occurrences.insert(
            key,
            FailureOccurrence {
                event_id: key,
                session_id: tu.session_id.clone(),
                project_id: tu.project_id,
                source: tu.source_name.clone(),
                model: tu.session_model.clone(),
                timestamp: tu.timestamp.clone(),
                command: tu.command.clone(),
                signature: signature.to_string(),
            },
        );
    }

    // Group failures by (project, signature).
    let mut grouped: BTreeMap<(Option<i64>, String), Vec<&FailureOccurrence>> = BTreeMap::new();
    for occ in occurrences.values() {
        grouped
            .entry((occ.project_id, occ.signature.clone()))
            .or_default()
            .push(occ);
    }

    // Observed successful recovery commands following a failed shell command.
    let mut recoveries: BTreeMap<(Option<i64>, String), BTreeMap<String, ObservedRecovery>> =
        BTreeMap::new();
    let mut by_session: BTreeMap<String, Vec<&crate::remediation::ToolUseInfo>> = BTreeMap::new();
    for tu in &tool_uses {
        by_session
            .entry(tu.session_id.clone())
            .or_default()
            .push(tu);
    }
    for uses in by_session.values_mut() {
        uses.sort_by_key(|tu| (tu.seq, tu.event_id));
        let mut pending_signature: Option<String> = None;
        for tu in uses.iter() {
            if !tu.is_shell {
                continue;
            }
            if tu.is_error {
                let content = tu.result_content.as_deref().unwrap_or(&tu.content);
                if let Some(sig) = classify_setup_failure_signature(content) {
                    pending_signature = Some(sig.to_string());
                }
                continue;
            }
            if tu.result_event_id.is_none() {
                continue;
            }
            let Some(sig) = pending_signature.take() else {
                continue;
            };
            let Some(command) = tu.command.as_deref() else {
                continue;
            };
            let normalized = normalize_command(command);
            if normalized.is_empty() {
                continue;
            }
            let entry = recoveries
                .entry((tu.project_id, sig))
                .or_default()
                .entry(normalized)
                .or_insert_with(|| ObservedRecovery {
                    count: 0,
                    sessions: BTreeSet::new(),
                    conditions: BTreeSet::new(),
                });
            entry.count += 1;
            entry.sessions.insert(tu.session_id.clone());
            entry
                .conditions
                .insert(format!("source={}", tu.source_name));
            if let Some(model) = tu.session_model.as_deref() {
                entry.conditions.insert(format!("model={model}"));
            }
        }
    }

    let mut findings = Vec::new();
    for ((finding_pid, signature), occs) in grouped {
        let supporting_sessions: BTreeSet<String> =
            occs.iter().map(|o| o.session_id.clone()).collect();
        let projects: BTreeSet<i64> = occs.iter().filter_map(|o| o.project_id).collect();
        if occs.len() < 2 || (supporting_sessions.len() < 2 && projects.len() < 2) {
            continue;
        }
        let mut sources = BTreeSet::new();
        let mut models = BTreeSet::new();
        let mut condition_counts: BTreeMap<String, i64> = BTreeMap::new();
        let mut first_ts = None;
        let mut last_ts = None;
        let mut event_ids = Vec::new();
        for occ in &occs {
            if !occ.source.is_empty() {
                sources.insert(occ.source.clone());
                *condition_counts
                    .entry(format!("source={}", occ.source))
                    .or_insert(0) += 1;
            }
            if let Some(model) = occ.model.as_deref().filter(|m| !m.trim().is_empty()) {
                models.insert(model.to_string());
                *condition_counts
                    .entry(format!("model={model}"))
                    .or_insert(0) += 1;
            }
            if let Some(pid) = occ.project_id {
                *condition_counts
                    .entry(format!("project={pid}"))
                    .or_insert(0) += 1;
            }
            if let Some(cmd) = occ.command.as_deref() {
                *condition_counts
                    .entry(format!("command={}", truncate_chars(cmd, 80)))
                    .or_insert(0) += 1;
            }
            update_observation_bounds(&mut first_ts, &mut last_ts, occ.timestamp.as_deref());
            if event_ids.len() < 24 {
                event_ids.push(occ.event_id);
            }
        }
        let observed_conditions: Vec<String> = condition_counts
            .iter()
            .map(|(key, count)| format!("{key} ({count})"))
            .collect();

        let matching_memory: Vec<&MemoryRecipe> = memory_recipes
            .iter()
            .filter(|recipe| {
                recipe_applies_to_project(recipe, finding_pid)
                    && recipe_matches_signature(recipe, &signature)
            })
            .collect();
        let memory_recipe = matching_memory
            .iter()
            .max_by(|a, b| {
                let a_specific = a.project_id.is_some();
                let b_specific = b.project_id.is_some();
                a_specific
                    .cmp(&b_specific)
                    .then_with(|| a.updated_at.cmp(&b.updated_at))
                    .then_with(|| a.id.cmp(&b.id))
            })
            .copied();

        let observed_recovery =
            recoveries
                .get(&(finding_pid, signature.clone()))
                .and_then(|commands| {
                    commands
                        .iter()
                        .max_by(|a, b| a.1.count.cmp(&b.1.count).then_with(|| b.0.cmp(a.0)))
                        .map(|(command, stats)| (command.to_string(), stats))
                });

        let recovery_recipe = if let Some(recipe) = memory_recipe {
            Some(RecoveryRecipe {
                source: format!("project_memory:{}", recipe.id),
                description: recipe.description.clone(),
                command: recipe.command.clone(),
                verification_command: recipe.verification_command.clone(),
                conditions: recipe.conditions.clone(),
                confirmed: recipe.confirmed,
                successful_observations: 1,
            })
        } else if let Some((command, stats)) = observed_recovery.as_ref() {
            Some(RecoveryRecipe {
                source: "observed_command".to_string(),
                description: format!(
                    "Observed a later successful command after the failure in {} session(s): `{}`. This is an observed sequence, not a proven causal fix.",
                    stats.sessions.len(),
                    truncate_chars(command, 120)
                ),
                command: Some(command.clone()),
                verification_command: Some(command.clone()),
                conditions: stats.conditions.iter().cloned().collect(),
                confirmed: true,
                successful_observations: stats.count,
            })
        } else {
            None
        };
        let suggested_verification_command = recovery_recipe.as_ref().and_then(|recipe| {
            recipe
                .verification_command
                .clone()
                .or_else(|| recipe.command.clone())
        });
        let mut evidence_refs = build_event_refs(&event_ids, &supporting_sessions, 24);
        if let Some(recipe) = memory_recipe {
            push_unique(&mut evidence_refs, format!("project_memory:{}", recipe.id));
        }

        findings.push(SetupFailureFinding {
            failure_signature: signature,
            project_id: finding_pid,
            occurrence_count: occs.len() as i64,
            supporting_sessions: supporting_sessions.into_iter().collect(),
            projects: projects.into_iter().collect(),
            sources: sources.into_iter().collect(),
            models: models.into_iter().collect(),
            observed_conditions,
            recovery_recipe,
            suggested_verification_command,
            evidence_refs,
            observation_period: observation_period(first_ts.as_deref(), last_ts.as_deref()),
            first_observed_at: first_ts,
            last_observed_at: last_ts,
        });
    }
    Ok(findings)
}

pub(crate) fn detect_setup_failure_candidates(
    conn: &Connection,
    scope_pid: Option<i64>,
) -> Result<Vec<Candidate>> {
    let findings = analyze_setup_failures(conn, scope_pid)?;
    let mut candidates = Vec::new();
    for finding in findings {
        let scope_key = format!(
            "project={};signature={}",
            finding
                .project_id
                .map(|p| p.to_string())
                .unwrap_or_else(|| "global".to_string()),
            finding.failure_signature
        );
        let recommendation_id =
            candidate_id(RecommendationCategory::RecurringSetupFailure, &scope_key);
        let project_label = finding
            .project_id
            .map(|p| format!("project #{p}"))
            .unwrap_or_else(|| "global scope".to_string());
        let mut impact = format!(
            "Setup failure signature '{}' recurred {} time(s) across {} session(s) in {}. Observed conditions: {}.",
            finding.failure_signature,
            finding.occurrence_count,
            finding.supporting_sessions.len(),
            project_label,
            if finding.observed_conditions.is_empty() {
                "none recorded".to_string()
            } else {
                finding.observed_conditions.join(", ")
            }
        );
        if let Some(recipe) = &finding.recovery_recipe {
            impact.push_str(&format!(
                " A previously successful compatible recovery recipe is available from {} with {} successful observation(s).",
                recipe.source, recipe.successful_observations
            ));
        } else {
            impact.push_str(" No previously successful compatible recovery recipe was observed.");
        }
        if let Some(cmd) = &finding.suggested_verification_command {
            impact.push_str(&format!(
                " Suggested verification command (for manual review only): `{}`. No command was executed.",
                truncate_chars(cmd, 160)
            ));
        }

        let proposed_intervention = if let Some(recipe) = &finding.recovery_recipe {
            let mut text = format!(
                "Review the previously successful recovery recipe from {}: {}. ",
                recipe.source, recipe.description
            );
            if let Some(cmd) = &recipe.command {
                text.push_str(&format!(
                    "Recovered command for manual review: `{}`. ",
                    truncate_chars(cmd, 160)
                ));
            }
            text.push_str(
                "Confirm the command is safe and still valid in the current environment before running it; Palinex never executes recovered commands automatically.",
            );
            text
        } else {
            format!(
                "Investigate the recurring setup failure '{}' and record a confirmed recovery recipe in project_memory after it is verified manually.",
                finding.failure_signature
            )
        };

        let expected_tradeoffs = "Recipes recovered from history may be stale or environment-specific. Validating them in the current environment requires manual effort, and Palinex does not claim savings without measured follow-up evidence.".to_string();
        let verification_method = match finding.suggested_verification_command.as_deref() {
            Some(cmd) => format!(
                "Manually run the suggested verification command `{}` in the affected environment, then confirm the failure signature no longer recurs in new sessions. Palinex never executes commands automatically.",
                truncate_chars(cmd, 160)
            ),
            None => format!(
                "Manually reproduce '{}', apply a fix, and confirm the failure signature no longer recurs in new sessions. Palinex never executes commands automatically.",
                finding.failure_signature
            ),
        };
        let confidence =
            if finding.recovery_recipe.is_some() && finding.supporting_sessions.len() >= 3 {
                Confidence::High
            } else if finding.recovery_recipe.is_some() || finding.occurrence_count >= 3 {
                Confidence::Medium
            } else {
                Confidence::Low
            };
        let state = if finding.recovery_recipe.is_some() {
            RecommendationState::Actionable
        } else {
            RecommendationState::Observed
        };

        let config_suggestion = finding.recovery_recipe.as_ref().and_then(|recipe| {
            memory_recipe_config_suggestion(conn, &finding, recipe, &verification_method)
        });

        let baseline_metric = json!({
            "failure_signature": finding.failure_signature.clone(),
            "occurrence_count": finding.occurrence_count,
            "supporting_sessions": finding.supporting_sessions.clone(),
            "projects": finding.projects.clone(),
            "recovery_recipe": finding.recovery_recipe.clone(),
            "suggested_verification_command": finding.suggested_verification_command.clone(),
            "latest_observation_at": finding.last_observed_at.clone(),
        });

        candidates.push(Candidate {
            recommendation_id,
            category: RecommendationCategory::RecurringSetupFailure,
            project_id: finding.project_id,
            harness_scope: if finding.sources.is_empty() {
                None
            } else {
                Some(finding.sources.join(","))
            },
            model_provider_scope: if finding.models.is_empty() {
                None
            } else {
                Some(finding.models.join(","))
            },
            problem_description: format!(
                "Recurring setup failure '{}' occurred {} time(s) across {} session(s) in {}.",
                finding.failure_signature,
                finding.occurrence_count,
                finding.supporting_sessions.len(),
                project_label
            ),
            evidence_refs: finding.evidence_refs,
            eligible_population: finding.occurrence_count,
            observation_period: finding.observation_period,
            observed_impact: impact,
            proposed_intervention,
            config_suggestion,
            expected_tradeoffs,
            verification_method,
            confidence,
            state,
            baseline_metric: Some(baseline_metric),
            latest_observation_at: finding.last_observed_at,
        });
    }
    Ok(candidates)
}

/// Only confirmed `project_memory` recipes that explicitly target a known
/// Palinex config key may produce a reviewable config suggestion.
fn memory_recipe_config_suggestion(
    conn: &Connection,
    finding: &SetupFailureFinding,
    recipe: &RecoveryRecipe,
    verification_method: &str,
) -> Option<crate::remediation::ConfigSuggestion> {
    if !recipe.source.starts_with("project_memory:") {
        return None;
    }
    let id: i64 = recipe
        .source
        .strip_prefix("project_memory:")?
        .parse()
        .ok()?;
    let recipes = load_memory_recipes(conn).ok()?;
    let memory = recipes.into_iter().find(|r| r.id == id)?;
    let key = memory.config_key.as_deref()?.trim();
    let value = memory.config_value.as_deref()?.trim();
    if !is_known_palinex_config_key(key) {
        return None;
    }
    build_config_suggestion(
        "config.toml",
        key,
        None,
        value,
        finding.evidence_refs.clone(),
        "This config change is suggested from a confirmed project_memory recipe; review its effect on the next scan and handoff.",
        verification_method,
        None,
    )
    .ok()
}

// ---------------------------------------------------------------------------
// Verification command friction
// ---------------------------------------------------------------------------

pub fn analyze_verification_friction(
    conn: &Connection,
    project_id: Option<i64>,
) -> Result<Vec<VerificationFrictionFinding>> {
    let scope_pid = match project_id {
        Some(pid) => Some(canonical_project_id(conn, pid)?),
        None => None,
    };
    let tool_uses = load_tool_uses(conn, scope_pid)?;
    struct CmdAgg {
        display: String,
        failure_count: i64,
        success_count: i64,
        sessions: BTreeSet<String>,
        event_ids: Vec<i64>,
        first_ts: Option<String>,
        last_ts: Option<String>,
    }
    let mut grouped: BTreeMap<(Option<i64>, String), CmdAgg> = BTreeMap::new();
    for tu in &tool_uses {
        if !tu.is_shell {
            continue;
        }
        let Some(command) = tu.command.as_deref() else {
            continue;
        };
        let normalized = normalize_command(command);
        if normalized.is_empty() || !is_verification_command(&normalized) {
            continue;
        }
        let key = normalized.to_ascii_lowercase();
        let entry = grouped
            .entry((tu.project_id, key))
            .or_insert_with(|| CmdAgg {
                display: truncate_chars(&normalized, 160),
                failure_count: 0,
                success_count: 0,
                sessions: BTreeSet::new(),
                event_ids: Vec::new(),
                first_ts: None,
                last_ts: None,
            });
        if tu.is_error {
            entry.failure_count += 1;
        } else if tu.result_event_id.is_some() {
            entry.success_count += 1;
        } else {
            continue;
        }
        entry.sessions.insert(tu.session_id.clone());
        if entry.event_ids.len() < 20 {
            entry.event_ids.push(tu.event_id);
        }
        update_observation_bounds(
            &mut entry.first_ts,
            &mut entry.last_ts,
            tu.timestamp.as_deref(),
        );
    }

    let mut out = Vec::new();
    for ((finding_pid, command_key), agg) in grouped {
        if agg.failure_count < 2 {
            continue;
        }
        let total = agg.failure_count + agg.success_count;
        let failure_rate = if total > 0 {
            agg.failure_count as f64 / total as f64
        } else {
            0.0
        };
        out.push(VerificationFrictionFinding {
            project_id: finding_pid,
            command: agg.display,
            command_key,
            failure_count: agg.failure_count,
            success_count: agg.success_count,
            failure_rate,
            evidence_refs: build_event_refs(&agg.event_ids, &agg.sessions, 24),
            supporting_sessions: agg.sessions.into_iter().collect(),
            observation_period: observation_period(agg.first_ts.as_deref(), agg.last_ts.as_deref()),
            first_observed_at: agg.first_ts,
            last_observed_at: agg.last_ts,
        });
    }
    Ok(out)
}

pub(crate) fn detect_verification_friction_candidates(
    conn: &Connection,
    scope_pid: Option<i64>,
) -> Result<Vec<Candidate>> {
    let findings = analyze_verification_friction(conn, scope_pid)?;
    let mut candidates = Vec::new();
    for finding in findings {
        let scope_key = format!(
            "project={};command={}",
            finding
                .project_id
                .map(|p| p.to_string())
                .unwrap_or_else(|| "global".to_string()),
            finding.command_key
        );
        let recommendation_id =
            candidate_id(RecommendationCategory::VerificationFriction, &scope_key);
        let project_label = finding
            .project_id
            .map(|p| format!("project #{p}"))
            .unwrap_or_else(|| "global scope".to_string());
        let observed_impact = format!(
            "Verification command `{}` failed {} time(s) and succeeded {} time(s) (failure rate {:.1}%) across {} session(s) in {}. Historical successes are not treated as current verification.",
            finding.command,
            finding.failure_count,
            finding.success_count,
            finding.failure_rate * 100.0,
            finding.supporting_sessions.len(),
            project_label
        );
        let proposed_intervention = format!(
            "Fix the failing verification path for `{}` first (prerequisites, working directory, or command arguments), then record the exact working verification command and prerequisites in AGENTS.md or project memory.",
            finding.command
        );
        let expected_tradeoffs = "Documenting and fixing the verification path takes manual effort. No time or cost savings are claimed without measured follow-up evidence.".to_string();
        let verification_method = format!(
            "Run `{}` manually in the affected environment and record whether it succeeds, then use follow-up measurement to compare the failure rate across new sessions.",
            finding.command
        );
        let confidence = if finding.failure_count >= 3 {
            Confidence::Medium
        } else {
            Confidence::Low
        };
        let state = if finding.failure_count >= 3 {
            RecommendationState::Actionable
        } else {
            RecommendationState::Observed
        };
        let baseline_metric = json!({
            "command": finding.command.clone(),
            "command_key": finding.command_key.clone(),
            "failure_count": finding.failure_count,
            "success_count": finding.success_count,
            "failure_rate": finding.failure_rate,
            "latest_observation_at": finding.last_observed_at.clone(),
        });
        candidates.push(Candidate {
            recommendation_id,
            category: RecommendationCategory::VerificationFriction,
            project_id: finding.project_id,
            harness_scope: None,
            model_provider_scope: None,
            problem_description: format!(
                "Verification command `{}` fails repeatedly in {}.",
                finding.command, project_label
            ),
            evidence_refs: finding.evidence_refs,
            eligible_population: finding.failure_count + finding.success_count,
            observation_period: finding.observation_period,
            observed_impact,
            proposed_intervention,
            config_suggestion: None,
            expected_tradeoffs,
            verification_method,
            confidence,
            state,
            baseline_metric: Some(baseline_metric),
            latest_observation_at: finding.last_observed_at,
        });
    }
    Ok(candidates)
}

// ---------------------------------------------------------------------------
// Follow-up helpers
// ---------------------------------------------------------------------------

pub(crate) struct NewerSignatureObservations {
    pub occurrences: i64,
    pub eligible_events: i64,
    pub event_ids: Vec<i64>,
}

pub(crate) fn signature_occurrences_after(
    conn: &Connection,
    project_id: Option<i64>,
    signature: &str,
    after_ts: &str,
) -> Result<NewerSignatureObservations> {
    let Some(after) = parse_ts(after_ts) else {
        return Ok(NewerSignatureObservations {
            occurrences: 0,
            eligible_events: 0,
            event_ids: Vec::new(),
        });
    };
    let (events, _) = load_events_scoped(conn, project_id)?;
    let mut eligible_events = 0_i64;
    let mut occurrences = 0_i64;
    let mut event_ids = Vec::new();
    for ev in &events {
        let Some(ts) = ev.timestamp.as_deref().and_then(parse_ts) else {
            continue;
        };
        if ts <= after {
            continue;
        }
        eligible_events += 1;
        if ev.event_type == "tool_result"
            && ev.is_error
            && classify_setup_failure_signature(&ev.content) == Some(signature)
        {
            occurrences += 1;
            if event_ids.len() < 16 {
                event_ids.push(ev.id);
            }
        }
    }
    Ok(NewerSignatureObservations {
        occurrences,
        eligible_events,
        event_ids,
    })
}

pub(crate) struct NewerCommandOutcomes {
    pub failures: i64,
    pub successes: i64,
    pub eligible_events: i64,
    pub event_ids: Vec<i64>,
}

pub(crate) fn command_outcomes_after(
    conn: &Connection,
    project_id: Option<i64>,
    command_key: &str,
    after_ts: &str,
) -> Result<NewerCommandOutcomes> {
    let Some(after) = parse_ts(after_ts) else {
        return Ok(NewerCommandOutcomes {
            failures: 0,
            successes: 0,
            eligible_events: 0,
            event_ids: Vec::new(),
        });
    };
    let eligible_events = count_events_after(conn, project_id, after_ts)?;
    let tool_uses = load_tool_uses(conn, project_id)?;
    let mut failures = 0_i64;
    let mut successes = 0_i64;
    let mut event_ids = Vec::new();
    for tu in &tool_uses {
        if !tu.is_shell {
            continue;
        }
        let Some(command) = tu.command.as_deref() else {
            continue;
        };
        if normalize_command(command).to_ascii_lowercase() != command_key {
            continue;
        }
        let Some(ts) = tu.timestamp.as_deref().and_then(parse_ts) else {
            continue;
        };
        if ts <= after {
            continue;
        }
        if tu.is_error {
            failures += 1;
            if event_ids.len() < 16 {
                event_ids.push(tu.event_id);
            }
        } else if tu.result_event_id.is_some() {
            successes += 1;
            if event_ids.len() < 16 {
                event_ids.push(tu.event_id);
            }
        }
    }
    Ok(NewerCommandOutcomes {
        failures,
        successes,
        eligible_events,
        event_ids,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    fn test_db() -> Connection {
        let conn = Connection::open_in_memory().expect("open memory db");
        for sql in [
            include_str!("../../migrations/001_initial.sql"),
            include_str!("../../migrations/002_analytics.sql"),
            include_str!("../../migrations/003_analytics_indexes.sql"),
            include_str!("../../migrations/004_telemetry_integrity.sql"),
            include_str!("../../migrations/005_semantic_intelligence.sql"),
            include_str!("../../migrations/006_optimizer_artifacts.sql"),
            include_str!("../../migrations/007_benchmarks_arena.sql"),
            include_str!("../../migrations/008_environments_lab.sql"),
            include_str!("../../migrations/009_context_ab.sql"),
            include_str!("../../migrations/010_executable_benchmarks.sql"),
            include_str!("../../migrations/011_perf_indexes.sql"),
        ] {
            conn.execute_batch(sql).expect("apply schema");
        }
        conn
    }

    #[test]
    fn confirmed_project_memory_recipe_is_returned_without_execution() {
        let conn = test_db();
        conn.execute(
            "INSERT INTO projects (id, name, root_path, created_at, updated_at)
             VALUES (1, 'repo', 'C:\\repo', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        conn.execute_batch(
            "CREATE TABLE project_memory (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                project_id INTEGER,
                kind TEXT,
                title TEXT,
                content TEXT,
                command TEXT,
                verification_command TEXT,
                failure_signature TEXT,
                confirmed INTEGER NOT NULL DEFAULT 0,
                conditions TEXT,
                created_at TEXT NOT NULL,
                updated_at TEXT NOT NULL
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO project_memory (
                project_id, kind, title, content, command, verification_command,
                failure_signature, confirmed, conditions, created_at, updated_at
             ) VALUES (1, 'setup', 'Install deps', 'Run npm install before tests', 'npm install',
                       'npm test', 'command not found', 1, 'node project', '2026-01-01T00:00:00Z',
                       '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        for (sid, ts) in [
            ("s1", "2026-01-01T10:00:00Z"),
            ("s2", "2026-01-02T10:00:00Z"),
        ] {
            conn.execute(
                "INSERT INTO sessions (
                    id, source_name, project_id, primary_model, started_at, ended_at
                 ) VALUES (?1, 'claude_code', 1, 'gpt-5', ?2, ?2)",
                params![sid, ts],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO events (
                    session_id, seq, timestamp, role, event_type, content, tool_name, is_error
                 ) VALUES (?1, 1, ?2, 'tool', 'tool_result', 'sh: npm: command not found', 'Bash', 1)",
                params![sid, ts],
            )
            .unwrap();
        }
        let findings = analyze_setup_failures(&conn, Some(1)).unwrap();
        assert_eq!(findings.len(), 1);
        let finding = &findings[0];
        assert_eq!(finding.failure_signature, "command not found");
        assert_eq!(finding.occurrence_count, 2);
        assert_eq!(finding.supporting_sessions.len(), 2);
        let recipe = finding.recovery_recipe.as_ref().expect("memory recipe");
        assert_eq!(recipe.source, "project_memory:1");
        assert_eq!(recipe.command.as_deref(), Some("npm install"));
        assert_eq!(
            finding.suggested_verification_command.as_deref(),
            Some("npm test")
        );
        assert!(finding
            .observed_conditions
            .iter()
            .any(|c| c.contains("source=claude_code")));
    }

    #[test]
    fn observed_successful_command_after_failure_is_reported_as_recipe() {
        let conn = test_db();
        conn.execute(
            "INSERT INTO projects (id, name, root_path, created_at, updated_at)
             VALUES (1, 'repo', 'C:\\repo', '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
        for (sid, ts) in [
            ("s1", "2026-01-01T10:00:00Z"),
            ("s2", "2026-01-02T10:00:00Z"),
        ] {
            conn.execute(
                "INSERT INTO sessions (id, source_name, project_id, primary_model, started_at, ended_at)
                 VALUES (?1, 'codex_cli', 1, 'gpt-5', ?2, ?2)",
                params![sid, ts],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO events (session_id, seq, timestamp, role, event_type, content, tool_name, is_error)
                 VALUES (?1, 1, ?2, 'assistant', 'tool_use', '{\"command\":\"npm test\"}', 'Bash', 0)",
                params![sid, ts],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO events (session_id, seq, timestamp, role, event_type, content, tool_name, is_error)
                 VALUES (?1, 2, ?2, 'tool', 'tool_result', 'No module named jest', 'Bash', 1)",
                params![sid, ts],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO events (session_id, seq, timestamp, role, event_type, content, tool_name, is_error)
                 VALUES (?1, 3, ?2, 'assistant', 'tool_use', '{\"command\":\"npm install\"}', 'Bash', 0)",
                params![sid, ts],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO events (session_id, seq, timestamp, role, event_type, content, tool_name, is_error)
                 VALUES (?1, 4, ?2, 'tool', 'tool_result', 'added packages', 'Bash', 0)",
                params![sid, ts],
            )
            .unwrap();
        }
        let findings = analyze_setup_failures(&conn, Some(1)).unwrap();
        assert_eq!(findings.len(), 1);
        let recipe = findings[0].recovery_recipe.as_ref().unwrap();
        assert_eq!(recipe.source, "observed_command");
        assert_eq!(recipe.command.as_deref(), Some("npm install"));
        assert!(recipe.successful_observations >= 2);
    }
}
