use anyhow::Result;
use chrono::Utc;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap, HashSet};

use crate::tasks::{load_tasks, TaskRecord};

use super::schema::SemanticTaskResult;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SemanticFinding {
    pub id: Option<i64>,
    pub finding_type: String,
    pub category: String,
    pub title: String,
    pub summary: String,
    /// "observed" for deterministic aggregation, "inferred" for model-derived.
    pub classification: String,
    /// "deterministic" or "model" (kept separately for explicit provenance).
    pub origin: String,
    pub evidence_task_ids: Vec<String>,
    pub evidence_event_ids: Vec<i64>,
    pub support_count: i64,
    pub confidence: f64,
    pub payload: serde_json::Value,
    pub config_hash: String,
    pub generated_at: String,
}

fn normalize_text(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches(|c: char| matches!(c, '.' | ',' | ';' | ':'))
        .to_ascii_lowercase()
}

fn inferred_confidence(support: i64) -> f64 {
    (0.4 + 0.1 * support.clamp(1, 4) as f64).min(0.8)
}

fn task_event_ids(task: &TaskRecord, roles: &[&str]) -> Vec<i64> {
    let mut ids: BTreeSet<i64> = BTreeSet::new();
    for r in &task.evidence_refs {
        if roles.is_empty() || roles.iter().any(|role| r.evidence_role == *role) {
            ids.insert(r.event_id);
        }
    }
    if ids.is_empty() {
        for id in &task.objective_event_ids {
            ids.insert(*id);
        }
    }
    ids.into_iter().collect()
}

fn parse_semantic(task: &TaskRecord) -> Option<SemanticTaskResult> {
    task.semantic_result
        .as_ref()
        .and_then(|v| serde_json::from_value::<SemanticTaskResult>(v.clone()).ok())
}

struct FindingBuilder {
    finding_type: String,
    category: String,
    title: String,
    summary: String,
    classification: String,
    origin: String,
    task_ids: BTreeSet<String>,
    event_ids: BTreeSet<i64>,
    support_count: i64,
    confidence: f64,
    payload: serde_json::Value,
}

fn push_finding(findings: &mut Vec<SemanticFinding>, config_hash: &str, b: FindingBuilder) {
    if b.task_ids.is_empty() {
        return;
    }
    let now = Utc::now().to_rfc3339();
    findings.push(SemanticFinding {
        id: None,
        finding_type: b.finding_type,
        category: b.category,
        title: b.title,
        summary: b.summary,
        classification: b.classification,
        origin: b.origin.clone(),
        evidence_task_ids: b.task_ids.into_iter().collect(),
        evidence_event_ids: b.event_ids.into_iter().collect(),
        support_count: b.support_count,
        confidence: b.confidence,
        payload: b.payload,
        config_hash: config_hash.to_string(),
        generated_at: now,
    });
}

pub fn aggregate_semantic_findings(
    conn: &Connection,
    config_hash: &str,
) -> Result<Vec<SemanticFinding>> {
    let tasks = load_tasks(conn, None)?;
    let mut findings: Vec<SemanticFinding> = Vec::new();

    // ---- Deterministic observations -------------------------------------
    // 1. Recurring failure categories (task inventory, observed).
    {
        let mut groups: HashMap<String, Vec<&TaskRecord>> = HashMap::new();
        for task in &tasks {
            for cat in &task.failure_categories {
                groups.entry(cat.clone()).or_default().push(task);
            }
        }
        let mut sorted: Vec<(String, Vec<&TaskRecord>)> = groups.into_iter().collect();
        sorted.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        for (cat, group) in sorted.into_iter().take(20) {
            if group.len() < 2 {
                continue;
            }
            let mut task_ids = BTreeSet::new();
            let mut event_ids = BTreeSet::new();
            let mut projects = BTreeSet::new();
            for t in &group {
                task_ids.insert(t.task_key.clone());
                for id in task_event_ids(t, &["error_evidence", "test_evidence"]) {
                    event_ids.insert(id);
                }
                if let Some(p) = t.project_id {
                    projects.insert(p);
                }
            }
            let support = group.len() as i64;
            push_finding(
                &mut findings,
                config_hash,
                FindingBuilder {
                    finding_type: "recurring_failure_category".to_string(),
                    category: "reliability".to_string(),
                    title: format!("{} tasks record failure category '{}'", support, cat),
                    summary: format!(
                        "{} tasks across {} linked project(s) record the deterministic failure category '{}'. This is an observed count of recorded tool errors, not a causal claim.",
                        support,
                        projects.len(),
                        cat
                    ),
                    classification: "observed".to_string(),
                    origin: "deterministic".to_string(),
                    task_ids,
                    event_ids,
                    support_count: support,
                    confidence: 1.0,
                    payload: serde_json::json!({
                        "origin": "deterministic",
                        "failure_category": cat,
                        "project_count": projects.len(),
                        "method": "group tasks by deterministic failure_categories_json",
                    }),
                },
            );
        }
    }

    // 2. Repeated requirements from deterministic inventory.
    {
        let mut groups: HashMap<String, Vec<&TaskRecord>> = HashMap::new();
        for task in &tasks {
            for req in &task.requirements {
                let key = normalize_text(req);
                if key.chars().count() >= 12 {
                    groups.entry(key).or_default().push(task);
                }
            }
        }
        for (text, group) in groups.into_iter().filter(|(_, g)| g.len() >= 2).take(20) {
            let mut task_ids = BTreeSet::new();
            let mut event_ids = BTreeSet::new();
            for t in &group {
                task_ids.insert(t.task_key.clone());
                for id in task_event_ids(t, &["later_requirement", "human_intervention"]) {
                    event_ids.insert(id);
                }
            }
            let support = group.len() as i64;
            push_finding(
                &mut findings,
                config_hash,
                FindingBuilder {
                    finding_type: "repeated_requirement_observed".to_string(),
                    category: "knowledge".to_string(),
                    title: format!("Requirement repeated in {} tasks", support),
                    summary: format!(
                        "A normalized later-requirement message appears in {} tasks. Deterministic text match; review the linked events before generating repository instructions.",
                        support
                    ),
                    classification: "observed".to_string(),
                    origin: "deterministic".to_string(),
                    task_ids,
                    event_ids,
                    support_count: support,
                    confidence: 1.0,
                    payload: serde_json::json!({
                        "origin": "deterministic",
                        "normalized_requirement": text,
                        "method": "normalized exact text match across tasks.requirements",
                    }),
                },
            );
        }
    }

    // 3. Deterministic unresolved high-activity work.
    {
        let mut group: Vec<&TaskRecord> = tasks
            .iter()
            .filter(|t| {
                t.eligible_for_semantic
                    && matches!(
                        t.outcome_classification.as_str(),
                        "inconclusive" | "claimed_unresolved"
                    )
                    && (t.error_count > 0 || t.tool_calls >= 10)
            })
            .collect();
        group.sort_by(|a, b| {
            b.error_count
                .cmp(&a.error_count)
                .then_with(|| b.tool_calls.cmp(&a.tool_calls))
                .then_with(|| a.task_key.cmp(&b.task_key))
        });
        if !group.is_empty() {
            group.truncate(25);
            let mut task_ids = BTreeSet::new();
            let mut event_ids = BTreeSet::new();
            let mut payload_tasks = Vec::new();
            for t in &group {
                task_ids.insert(t.task_key.clone());
                for id in task_event_ids(t, &[]) {
                    event_ids.insert(id);
                }
                payload_tasks.push(serde_json::json!({
                    "task_key": t.task_key,
                    "session_id": t.session_id,
                    "project_id": t.project_id,
                    "tool_calls": t.tool_calls,
                    "error_count": t.error_count,
                    "outcome_classification": t.outcome_classification,
                }));
            }
            let support = group.len() as i64;
            push_finding(
                &mut findings,
                config_hash,
                FindingBuilder {
                    finding_type: "unresolved_historical_work".to_string(),
                    category: "lifecycle".to_string(),
                    title: format!("{} high-activity tasks have unresolved or inconclusive evidence", support),
                    summary: format!(
                        "{} tasks with recorded errors or substantial tool activity have inconclusive or claimed-unresolved outcomes. Inactivity or missing completion claims are not proof of abandonment or failure.",
                        support
                    ),
                    classification: "observed".to_string(),
                    origin: "deterministic".to_string(),
                    task_ids,
                    event_ids,
                    support_count: support,
                    confidence: 1.0,
                    payload: serde_json::json!({
                        "origin": "deterministic",
                        "tasks": payload_tasks,
                        "method": "outcome in inconclusive/claimed_unresolved and (error_count>0 or tool_calls>=10)",
                    }),
                },
            );
        }
    }

    // 4. Deterministic executable-environment candidates.
    {
        let group: Vec<&TaskRecord> = tasks
            .iter()
            .filter(|t| {
                matches!(
                    t.verification_readiness.level.as_str(),
                    "candidate_high" | "candidate_medium"
                ) && t.resolution_evidence.test_runs > 0
            })
            .collect();
        if !group.is_empty() {
            let mut task_ids = BTreeSet::new();
            let mut event_ids = BTreeSet::new();
            let mut payload_tasks = Vec::new();
            for t in &group {
                task_ids.insert(t.task_key.clone());
                for id in task_event_ids(t, &["test_evidence", "error_evidence"]) {
                    event_ids.insert(id);
                }
                payload_tasks.push(serde_json::json!({
                    "task_key": t.task_key,
                    "session_id": t.session_id,
                    "project_id": t.project_id,
                    "readiness_level": t.verification_readiness.level,
                    "signals": t.verification_readiness.signals,
                    "missing_evidence": t.verification_readiness.missing_evidence,
                    "test_runs": t.resolution_evidence.test_runs,
                    "test_failures": t.resolution_evidence.test_failures,
                }));
            }
            let support = group.len() as i64;
            push_finding(
                &mut findings,
                config_hash,
                FindingBuilder {
                    finding_type: "candidate_executable_environment_observed".to_string(),
                    category: "evaluation".to_string(),
                    title: format!("{} tasks have deterministic test/verification evidence", support),
                    summary: format!(
                        "{} tasks have recorded test commands and project links. They remain unverified: base commit, workspace state, hidden tests and independent execution are still required.",
                        support
                    ),
                    classification: "observed".to_string(),
                    origin: "deterministic".to_string(),
                    task_ids,
                    event_ids,
                    support_count: support,
                    confidence: 1.0,
                    payload: serde_json::json!({
                        "origin": "deterministic",
                        "tasks": payload_tasks,
                        "verification_status": "unverified",
                    }),
                },
            );
        }
    }

    // ---- Model-derived findings (clearly separated as inferred) ---------
    let mut semantic_tasks: Vec<(&TaskRecord, SemanticTaskResult)> = Vec::new();
    for task in &tasks {
        if let Some(result) = parse_semantic(task) {
            semantic_tasks.push((task, result));
        }
    }

    // 5. Repeated developer requirements (semantic).
    {
        let mut groups: HashMap<String, Vec<(&TaskRecord, Vec<i64>)>> = HashMap::new();
        for (task, result) in &semantic_tasks {
            for claim in &result.requirements {
                let key = normalize_text(&claim.text);
                if key.chars().count() >= 8 {
                    groups
                        .entry(key)
                        .or_default()
                        .push((*task, claim.evidence_event_ids.clone()));
                }
            }
        }
        #[allow(clippy::type_complexity)]
        let mut sorted: Vec<(String, Vec<(&TaskRecord, Vec<i64>)>)> = groups
            .into_iter()
            .filter(|(_, g)| {
                let unique: HashSet<&str> = g.iter().map(|(t, _)| t.task_key.as_str()).collect();
                unique.len() >= 2
            })
            .collect();
        sorted.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        for (text, group) in sorted.into_iter().take(25) {
            let mut task_ids = BTreeSet::new();
            let mut event_ids = BTreeSet::new();
            for (t, ids) in &group {
                task_ids.insert(t.task_key.clone());
                for id in ids {
                    event_ids.insert(*id);
                }
            }
            let support = task_ids.len() as i64;
            push_finding(
                &mut findings,
                config_hash,
                FindingBuilder {
                    finding_type: "repeated_requirement_inferred".to_string(),
                    category: "knowledge".to_string(),
                    title: format!("Model-inferred requirement repeated across {} tasks", support),
                    summary: format!(
                        "Model-inferred requirement appears in {} tasks. This is a semantic clustering result, not a deterministic count; review linked tasks/events.",
                        support
                    ),
                    classification: "inferred".to_string(),
                    origin: "model".to_string(),
                    task_ids,
                    event_ids,
                    support_count: support,
                    confidence: inferred_confidence(support),
                    payload: serde_json::json!({
                        "origin": "model",
                        "normalized_requirement": text,
                        "confidence_method": "0.4 + 0.1 * min(support,4), capped at 0.8 for model-inferred clusters",
                    }),
                },
            );
        }
    }

    // 6. Recurring implementation problems (semantic failure patterns).
    {
        let mut groups: HashMap<String, Vec<(&TaskRecord, Vec<i64>)>> = HashMap::new();
        for (task, result) in &semantic_tasks {
            for claim in &result.failure_patterns {
                let key = normalize_text(&claim.text);
                if key.chars().count() >= 8 {
                    groups
                        .entry(key)
                        .or_default()
                        .push((*task, claim.evidence_event_ids.clone()));
                }
            }
        }
        #[allow(clippy::type_complexity)]
        let mut sorted: Vec<(String, Vec<(&TaskRecord, Vec<i64>)>)> = groups
            .into_iter()
            .filter(|(_, g)| {
                let unique: HashSet<&str> = g.iter().map(|(t, _)| t.task_key.as_str()).collect();
                unique.len() >= 2
            })
            .collect();
        sorted.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        for (text, group) in sorted.into_iter().take(25) {
            let mut task_ids = BTreeSet::new();
            let mut event_ids = BTreeSet::new();
            for (t, ids) in &group {
                task_ids.insert(t.task_key.clone());
                for id in ids {
                    event_ids.insert(*id);
                }
            }
            let support = task_ids.len() as i64;
            push_finding(
                &mut findings,
                config_hash,
                FindingBuilder {
                    finding_type: "recurring_implementation_problem_inferred".to_string(),
                    category: "reliability".to_string(),
                    title: format!("Model-inferred problem repeated across {} tasks", support),
                    summary: format!(
                        "Model-inferred failure pattern appears in {} tasks. Verify against linked error evidence before acting.",
                        support
                    ),
                    classification: "inferred".to_string(),
                    origin: "model".to_string(),
                    task_ids,
                    event_ids,
                    support_count: support,
                    confidence: inferred_confidence(support),
                    payload: serde_json::json!({
                        "origin": "model",
                        "normalized_failure_pattern": text,
                        "confidence_method": "0.4 + 0.1 * min(support,4), capped at 0.8 for model-inferred clusters",
                    }),
                },
            );
        }
    }

    // 7. Repeated troubleshooting workflows (semantic interventions).
    {
        let mut groups: HashMap<String, Vec<(&TaskRecord, Vec<i64>)>> = HashMap::new();
        for (task, result) in &semantic_tasks {
            for claim in &result.interventions {
                let key = normalize_text(&claim.text);
                if key.chars().count() >= 8 {
                    groups
                        .entry(key)
                        .or_default()
                        .push((*task, claim.evidence_event_ids.clone()));
                }
            }
        }
        #[allow(clippy::type_complexity)]
        let mut sorted: Vec<(String, Vec<(&TaskRecord, Vec<i64>)>)> = groups
            .into_iter()
            .filter(|(_, g)| {
                let unique: HashSet<&str> = g.iter().map(|(t, _)| t.task_key.as_str()).collect();
                unique.len() >= 2
            })
            .collect();
        sorted.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        for (text, group) in sorted.into_iter().take(20) {
            let mut task_ids = BTreeSet::new();
            let mut event_ids = BTreeSet::new();
            for (t, ids) in &group {
                task_ids.insert(t.task_key.clone());
                for id in ids {
                    event_ids.insert(*id);
                }
            }
            let support = task_ids.len() as i64;
            push_finding(
                &mut findings,
                config_hash,
                FindingBuilder {
                    finding_type: "repeated_troubleshooting_workflow_inferred".to_string(),
                    category: "automation".to_string(),
                    title: format!("Model-inferred troubleshooting pattern across {} tasks", support),
                    summary: format!(
                        "Model-inferred intervention/troubleshooting pattern appears in {} tasks. Review supporting events before turning it into a guide or skill.",
                        support
                    ),
                    classification: "inferred".to_string(),
                    origin: "model".to_string(),
                    task_ids,
                    event_ids,
                    support_count: support,
                    confidence: inferred_confidence(support),
                    payload: serde_json::json!({
                        "origin": "model",
                        "normalized_intervention": text,
                        "confidence_method": "0.4 + 0.1 * min(support,4), capped at 0.8 for model-inferred clusters",
                    }),
                },
            );
        }
    }

    // 8. Candidate repository instructions (knowledge candidates grouped by project).
    {
        #[allow(clippy::type_complexity)]
        let mut groups: HashMap<(Option<i64>, String), Vec<(&TaskRecord, Vec<i64>)>> =
            HashMap::new();
        for (task, result) in &semantic_tasks {
            for claim in &result.knowledge_candidates {
                let key = normalize_text(&claim.text);
                if key.chars().count() >= 8 {
                    groups
                        .entry((task.project_id, key))
                        .or_default()
                        .push((*task, claim.evidence_event_ids.clone()));
                }
            }
        }
        #[allow(clippy::type_complexity)]
        let mut sorted: Vec<((Option<i64>, String), Vec<(&TaskRecord, Vec<i64>)>)> =
            groups.into_iter().collect();
        sorted.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0 .1.cmp(&b.0 .1)));
        for ((project_id, text), group) in sorted.into_iter().take(25) {
            let mut task_ids = BTreeSet::new();
            let mut event_ids = BTreeSet::new();
            for (t, ids) in &group {
                task_ids.insert(t.task_key.clone());
                for id in ids {
                    event_ids.insert(*id);
                }
            }
            let support = task_ids.len() as i64;
            push_finding(
                &mut findings,
                config_hash,
                FindingBuilder {
                    finding_type: "candidate_repository_instruction_inferred".to_string(),
                    category: "knowledge".to_string(),
                    title: format!("Candidate repository instruction from {} task(s)", support),
                    summary: format!(
                        "Model-inferred knowledge candidate for project {}. Validate against repository evidence before writing AGENTS.md/CLAUDE.md/skills.",
                        project_id.map(|p| p.to_string()).unwrap_or_else(|| "unlinked".to_string())
                    ),
                    classification: "inferred".to_string(),
                    origin: "model".to_string(),
                    task_ids,
                    event_ids,
                    support_count: support,
                    confidence: inferred_confidence(support),
                    payload: serde_json::json!({
                        "origin": "model",
                        "project_id": project_id,
                        "normalized_knowledge": text,
                        "confidence_method": "0.4 + 0.1 * min(support,4), capped at 0.8 for model-inferred clusters",
                    }),
                },
            );
        }
    }

    // 9. Similar previously solved problems (candidate task relationships + semantic resolution).
    {
        let by_key: HashMap<&str, (&TaskRecord, Option<SemanticTaskResult>)> = semantic_tasks
            .iter()
            .map(|(t, r)| (t.task_key.as_str(), (*t, Some(r.clone()))))
            .collect();
        let mut seen: HashSet<(String, String)> = HashSet::new();
        for (task, _) in &semantic_tasks {
            for rel in &task.related_tasks {
                let other_key = if rel.from_task_key == task.task_key {
                    rel.to_task_key.as_str()
                } else {
                    rel.from_task_key.as_str()
                };
                let Some((other, other_sem)) = by_key.get(other_key) else {
                    continue;
                };
                let other_sem = other_sem.as_ref();
                let Some(_) = other_sem else {
                    continue;
                };
                let pair = if task.task_key < other.task_key {
                    (task.task_key.clone(), other.task_key.clone())
                } else {
                    (other.task_key.clone(), task.task_key.clone())
                };
                if !seen.insert(pair) {
                    continue;
                }
                let resolved = parse_semantic(task)
                    .map(|r| r.resolution.status != "inconclusive")
                    .unwrap_or(false)
                    || parse_semantic(other)
                        .map(|r| r.resolution.status != "inconclusive")
                        .unwrap_or(false);
                if !resolved {
                    continue;
                }
                let mut task_ids = BTreeSet::new();
                task_ids.insert(task.task_key.clone());
                task_ids.insert(other.task_key.clone());
                let mut event_ids = BTreeSet::new();
                for id in task_event_ids(task, &[]) {
                    event_ids.insert(id);
                }
                for id in task_event_ids(other, &[]) {
                    event_ids.insert(id);
                }
                push_finding(
                    &mut findings,
                    config_hash,
                    FindingBuilder {
                        finding_type: "similar_previously_solved_problem_inferred".to_string(),
                        category: "knowledge".to_string(),
                        title: "Candidate similar tasks with resolution claim".to_string(),
                        summary: format!(
                            "Tasks {} and {} are linked by bounded candidate evidence and at least one has a non-inconclusive model resolution claim. Relationship is a candidate, not proof of duplicate work.",
                            task.task_key, other.task_key
                        ),
                        classification: "inferred".to_string(),
                        origin: "model".to_string(),
                        task_ids,
                        event_ids,
                        support_count: 2,
                        confidence: rel.confidence.min(0.8),
                        payload: serde_json::json!({
                            "origin": "model",
                            "relation": rel,
                            "note": "bounded candidate relationship; tasks were not merged",
                        }),
                    },
                );
                if seen.len() >= 30 {
                    break;
                }
            }
            if seen.len() >= 30 {
                break;
            }
        }
    }

    // 10. Candidate deterministic automation (semantic automation candidates).
    {
        let mut groups: HashMap<String, Vec<(&TaskRecord, Vec<i64>)>> = HashMap::new();
        for (task, result) in &semantic_tasks {
            for claim in &result.automation_candidates {
                let key = normalize_text(&claim.text);
                if key.chars().count() >= 8 {
                    groups
                        .entry(key)
                        .or_default()
                        .push((*task, claim.evidence_event_ids.clone()));
                }
            }
        }
        #[allow(clippy::type_complexity)]
        #[allow(clippy::type_complexity)]
        let mut sorted: Vec<(String, Vec<(&TaskRecord, Vec<i64>)>)> = groups.into_iter().collect();
        sorted.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
        for (text, group) in sorted.into_iter().take(25) {
            let mut task_ids = BTreeSet::new();
            let mut event_ids = BTreeSet::new();
            for (t, ids) in &group {
                task_ids.insert(t.task_key.clone());
                for id in ids {
                    event_ids.insert(*id);
                }
            }
            let support = task_ids.len() as i64;
            push_finding(
                &mut findings,
                config_hash,
                FindingBuilder {
                    finding_type: "candidate_deterministic_automation_inferred".to_string(),
                    category: "automation".to_string(),
                    title: format!("Candidate deterministic automation from {} task(s)", support),
                    summary: format!(
                        "Model-inferred automation candidate supported by {} task(s). Prefer deterministic scripts/hooks; verify frequency and value before implementation.",
                        support
                    ),
                    classification: "inferred".to_string(),
                    origin: "model".to_string(),
                    task_ids,
                    event_ids,
                    support_count: support,
                    confidence: inferred_confidence(support),
                    payload: serde_json::json!({
                        "origin": "model",
                        "normalized_automation": text,
                        "confidence_method": "0.4 + 0.1 * min(support,4), capped at 0.8 for model-inferred clusters",
                    }),
                },
            );
        }
    }

    // 11. Candidate executable environments (semantic).
    {
        for (task, result) in semantic_tasks.iter().take(200) {
            if !result.environment_readiness.candidate {
                continue;
            }
            let mut task_ids = BTreeSet::new();
            task_ids.insert(task.task_key.clone());
            let mut event_ids: BTreeSet<i64> = result
                .environment_readiness
                .evidence_event_ids
                .iter()
                .copied()
                .collect();
            for id in task_event_ids(task, &["test_evidence"]) {
                event_ids.insert(id);
            }
            push_finding(
                &mut findings,
                config_hash,
                FindingBuilder {
                    finding_type: "candidate_executable_environment_inferred".to_string(),
                    category: "evaluation".to_string(),
                    title: format!("Model-inferred environment candidate {}", task.task_key),
                    summary: format!(
                        "Model marked task {} as an environment candidate. Verification status remains unverified; missing evidence: {}.",
                        task.task_key,
                        result.environment_readiness.missing_evidence.join(", ")
                    ),
                    classification: "inferred".to_string(),
                    origin: "model".to_string(),
                    task_ids,
                    event_ids,
                    support_count: 1,
                    confidence: 0.5,
                    payload: serde_json::json!({
                        "origin": "model",
                        "task_key": task.task_key,
                        "project_id": task.project_id,
                        "missing_evidence": result.environment_readiness.missing_evidence,
                        "verification_status": "unverified",
                    }),
                },
            );
        }
    }

    // Persist findings for this config_hash (replace prior aggregate).
    persist_findings(conn, config_hash, &mut findings)?;
    Ok(findings)
}

fn persist_findings(
    conn: &Connection,
    config_hash: &str,
    findings: &mut [SemanticFinding],
) -> Result<()> {
    conn.execute(
        "DELETE FROM semantic_findings WHERE config_hash=?1",
        params![config_hash],
    )?;
    for finding in findings.iter_mut() {
        let payload = serde_json::json!({
            "origin": finding.origin,
            "details": finding.payload,
        });
        conn.execute(
            "INSERT INTO semantic_findings (finding_type, category, title, summary, classification,
                evidence_task_ids_json, evidence_event_ids_json, support_count, confidence,
                payload_json, config_hash, generated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12)",
            params![
                finding.finding_type,
                finding.category,
                finding.title,
                finding.summary,
                finding.classification,
                serde_json::to_string(&finding.evidence_task_ids)?,
                serde_json::to_string(&finding.evidence_event_ids)?,
                finding.support_count,
                finding.confidence,
                serde_json::to_string(&payload)?,
                finding.config_hash,
                finding.generated_at
            ],
        )?;
        finding.id = Some(conn.last_insert_rowid());
    }
    Ok(())
}

pub fn get_semantic_findings(
    conn: &Connection,
    finding_type: Option<&str>,
    classification: Option<&str>,
    config_hash: Option<&str>,
) -> Result<Vec<SemanticFinding>> {
    let mut sql = String::from(
        "SELECT id, finding_type, category, title, summary, classification,
                evidence_task_ids_json, evidence_event_ids_json, support_count, confidence,
                payload_json, config_hash, generated_at
         FROM semantic_findings WHERE 1=1",
    );
    let mut args: Vec<rusqlite::types::Value> = Vec::new();
    if let Some(ft) = finding_type {
        sql.push_str(&format!(" AND finding_type = ?{}", args.len() + 1));
        args.push(rusqlite::types::Value::Text(ft.to_string()));
    }
    if let Some(cl) = classification {
        sql.push_str(&format!(" AND classification = ?{}", args.len() + 1));
        args.push(rusqlite::types::Value::Text(cl.to_string()));
    }
    if let Some(ch) = config_hash {
        sql.push_str(&format!(" AND config_hash = ?{}", args.len() + 1));
        args.push(rusqlite::types::Value::Text(ch.to_string()));
    }
    sql.push_str(" ORDER BY classification ASC, support_count DESC, id ASC");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), |r| {
        let payload_raw: String = r.get(10)?;
        let payload: serde_json::Value =
            serde_json::from_str(&payload_raw).unwrap_or(serde_json::Value::Null);
        let origin = payload
            .get("origin")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        Ok(SemanticFinding {
            id: Some(r.get(0)?),
            finding_type: r.get(1)?,
            category: r.get(2)?,
            title: r.get(3)?,
            summary: r.get(4)?,
            classification: r.get(5)?,
            origin,
            evidence_task_ids: serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default(),
            evidence_event_ids: serde_json::from_str(&r.get::<_, String>(7)?).unwrap_or_default(),
            support_count: r.get(8)?,
            confidence: r.get(9)?,
            payload,
            config_hash: r.get(11)?,
            generated_at: r.get(12)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}
