//! Benchmark CRUD, natural-language generation, session-derived tasks,
//! validation persistence, and portable JSON/JSONL import/export.

use anyhow::{anyhow, Context, Result};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

use crate::inference::{CancellationToken, ChatMessage, CompletionRequest, SemanticBackend};
use crate::redaction::{RedactionPolicy, Redactor};
use crate::tasks::{classify_error_content, load_classified_session_events, ClassifiedEvent};

use super::schema::{
    constraints_to_json, normalize_origin, now_rfc3339, parse_constraints_json, parse_json_value,
    validate_origin, validate_verification_type, Benchmark, BenchmarkDetail, BenchmarkTaskFull,
    BenchmarkTaskPublic, FromSessionRequest, GenerateNlRequest, GeneratedTask,
    GeneratedTasksResponse, HiddenTest, NewBenchmark, NewBenchmarkTask, PortableBenchmark,
    PortableBenchmarkMeta, PortableHiddenTest, PortableTask, ValidateBenchmarkResponse,
    BENCHMARK_EXPORT_FORMAT, VALID_VERIFICATION_TYPES,
};
use super::verifiers::{validate_task_parts, validate_task_with_options, ValidationReport};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportFormat {
    Json,
    Jsonl,
}

impl ExportFormat {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.unwrap_or("json").trim().to_ascii_lowercase().as_str() {
            "jsonl" | "ndjson" => ExportFormat::Jsonl,
            _ => ExportFormat::Json,
        }
    }
}

fn row_to_benchmark(row: &rusqlite::Row<'_>) -> rusqlite::Result<Benchmark> {
    Ok(Benchmark {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        version: row.get(3)?,
        origin: row.get(4)?,
        language: row.get(5)?,
        created_at: row.get(6)?,
        updated_at: row.get(7)?,
        task_count: row.get(8)?,
        has_executable_tasks: row.get::<_, i64>(9)? != 0,
    })
}

pub fn list_benchmarks(conn: &Connection) -> Result<Vec<Benchmark>> {
    let mut stmt = conn.prepare(
        "SELECT b.id, b.name, b.description, b.version, b.origin, b.language,
                b.created_at, b.updated_at,
                (SELECT COUNT(*) FROM benchmark_tasks t WHERE t.benchmark_id = b.id),
                EXISTS(SELECT 1 FROM benchmark_tasks t WHERE t.benchmark_id = b.id AND t.verification_type IN ('git_patch_test','python_exec'))
         FROM benchmarks b
         ORDER BY b.created_at DESC, b.id DESC",
    )?;
    let rows = stmt.query_map([], row_to_benchmark)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn get_benchmark_row(conn: &Connection, benchmark_id: i64) -> Result<Option<Benchmark>> {
    Ok(conn
        .query_row(
            "SELECT b.id, b.name, b.description, b.version, b.origin, b.language,
                    b.created_at, b.updated_at,
                    (SELECT COUNT(*) FROM benchmark_tasks t WHERE t.benchmark_id = b.id),
                    EXISTS(SELECT 1 FROM benchmark_tasks t WHERE t.benchmark_id = b.id AND t.verification_type IN ('git_patch_test','python_exec'))
             FROM benchmarks b WHERE b.id = ?1",
            params![benchmark_id],
            row_to_benchmark,
        )
        .optional()?)
}

fn row_to_public_task(row: &rusqlite::Row<'_>) -> rusqlite::Result<BenchmarkTaskPublic> {
    Ok(BenchmarkTaskPublic {
        id: row.get(0)?,
        benchmark_id: row.get(1)?,
        title: row.get(2)?,
        category: row.get(3)?,
        difficulty: row.get(4)?,
        origin: row.get(5)?,
        source_session_id: row.get(6)?,
        prompt: row.get(7)?,
        starter_code: row.get(8)?,
        constraints_json: row.get(9)?,
        validation_status: row.get(10)?,
        validation_report_json: row.get(11)?,
        created_at: row.get(12)?,
    })
}

fn row_to_full_task(row: &rusqlite::Row<'_>) -> rusqlite::Result<BenchmarkTaskFull> {
    Ok(BenchmarkTaskFull {
        id: row.get(0)?,
        benchmark_id: row.get(1)?,
        title: row.get(2)?,
        category: row.get(3)?,
        difficulty: row.get(4)?,
        origin: row.get(5)?,
        source_session_id: row.get(6)?,
        prompt: row.get(7)?,
        starter_code: row.get(8)?,
        constraints_json: row.get(9)?,
        verification_type: row.get(10)?,
        verification_spec_json: row.get(11)?,
        reference_solution: row.get(12)?,
        validation_status: row.get(13)?,
        validation_report_json: row.get(14)?,
        created_at: row.get(15)?,
    })
}

pub fn get_full_tasks(conn: &Connection, benchmark_id: i64) -> Result<Vec<BenchmarkTaskFull>> {
    let mut stmt = conn.prepare(
        "SELECT id, benchmark_id, title, category, difficulty, origin, source_session_id,
                prompt, starter_code, constraints_json, verification_type, verification_spec_json,
                reference_solution, validation_status, validation_report_json, created_at
         FROM benchmark_tasks WHERE benchmark_id = ?1 ORDER BY id ASC",
    )?;
    let rows = stmt.query_map(params![benchmark_id], row_to_full_task)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn get_benchmark_detail(
    conn: &Connection,
    benchmark_id: i64,
) -> Result<Option<BenchmarkDetail>> {
    let Some(benchmark) = get_benchmark_row(conn, benchmark_id)? else {
        return Ok(None);
    };
    let mut task_stmt = conn.prepare(
        "SELECT id, benchmark_id, title, category, difficulty, origin, source_session_id,
                prompt, starter_code, constraints_json, validation_status,
                validation_report_json, created_at
         FROM benchmark_tasks WHERE benchmark_id = ?1 ORDER BY id ASC",
    )?;
    let tasks = task_stmt
        .query_map(params![benchmark_id], row_to_public_task)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut hidden_stmt = conn.prepare(
        "SELECT id, verification_type, verification_spec_json, reference_solution
         FROM benchmark_tasks WHERE benchmark_id = ?1 ORDER BY id ASC",
    )?;
    let hidden_tests = hidden_stmt
        .query_map(params![benchmark_id], |r| {
            Ok(HiddenTest {
                task_id: r.get(0)?,
                verification_type: r.get(1)?,
                verification_spec_json: r.get(2)?,
                reference_solution: r.get(3)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(Some(BenchmarkDetail {
        benchmark,
        tasks,
        hidden_tests,
    }))
}

pub fn create_benchmark(conn: &Connection, input: &NewBenchmark) -> Result<i64> {
    let name = input.name.trim();
    if name.is_empty() {
        return Err(anyhow!("benchmark name must not be empty"));
    }
    let origin = normalize_origin(input.origin.as_deref(), "synthetic");
    validate_origin(&origin)?;
    let version = input
        .version
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("1");
    let now = now_rfc3339();
    conn.execute(
        "INSERT INTO benchmarks (name, description, version, origin, language, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
        params![
            name,
            input.description,
            version,
            origin,
            input.language,
            now
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn insert_task(conn: &Connection, benchmark_id: i64, input: &NewBenchmarkTask) -> Result<i64> {
    let prompt = input.prompt.trim();
    if prompt.is_empty() {
        return Err(anyhow!("task prompt must not be empty"));
    }
    let title = if input.title.trim().is_empty() {
        "Untitled task".to_string()
    } else {
        input.title.trim().to_string()
    };
    validate_verification_type(&input.verification_type)?;
    let spec_val: Value = serde_json::from_str(&input.verification_spec_json)
        .with_context(|| "verification_spec_json must be valid JSON")?;
    if !spec_val.is_object() && input.verification_type != "json_schema" {
        return Err(anyhow!("verification_spec_json must be a JSON object"));
    }
    let origin = normalize_origin(input.origin.as_deref(), "synthetic");
    validate_origin(&origin)?;
    let constraints_json = input
        .constraints_json
        .clone()
        .unwrap_or_else(|| "[]".to_string());
    // Validate constraints JSON is an array of strings (normalize invalid to []).
    let constraints_json = constraints_to_json(&parse_constraints_json(&constraints_json));
    let validation_status = input
        .validation_status
        .as_deref()
        .filter(|s| matches!(*s, "draft" | "validated" | "failed_validation"))
        .unwrap_or("draft");
    let validation_report_json = input
        .validation_report_json
        .clone()
        .unwrap_or_else(|| "{}".to_string());
    let now = now_rfc3339();
    conn.execute(
        "INSERT INTO benchmark_tasks (
            benchmark_id, title, category, difficulty, origin, source_session_id,
            prompt, starter_code, constraints_json, verification_type,
            verification_spec_json, reference_solution, validation_status,
            validation_report_json, created_at
         ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15)",
        params![
            benchmark_id,
            title,
            input.category,
            input.difficulty,
            origin,
            input.source_session_id,
            prompt,
            input.starter_code,
            constraints_json,
            input.verification_type,
            input.verification_spec_json,
            input.reference_solution,
            validation_status,
            validation_report_json,
            now
        ],
    )?;
    Ok(conn.last_insert_rowid())
}

pub fn update_task_validation(
    conn: &Connection,
    task_id: i64,
    report: &ValidationReport,
) -> Result<()> {
    let report_json = serde_json::to_string(report)?;
    conn.execute(
        "UPDATE benchmark_tasks SET validation_status = ?1, validation_report_json = ?2 WHERE id = ?3",
        params![report.validation_status, report_json, task_id],
    )?;
    Ok(())
}

#[allow(dead_code)]
pub fn validate_benchmark_tasks(
    conn: &Connection,
    benchmark_id: i64,
) -> Result<ValidateBenchmarkResponse> {
    validate_benchmark_tasks_with_options(conn, benchmark_id, false)
}

/// True when the benchmark contains `python_exec` tasks and no
/// `git_patch_test` tasks. Structural-only validation demotes every
/// `python_exec` task to `failed_validation`, so callers that did not
/// explicitly disable the execution check should run it for these benchmarks.
pub fn benchmark_requires_execution_check(conn: &Connection, benchmark_id: i64) -> Result<bool> {
    if get_benchmark_row(conn, benchmark_id)?.is_none() {
        return Err(anyhow!("benchmark not found: {benchmark_id}"));
    }
    let mut stmt =
        conn.prepare("SELECT verification_type FROM benchmark_tasks WHERE benchmark_id = ?1")?;
    let rows = stmt.query_map(params![benchmark_id], |row| row.get::<_, String>(0))?;
    let mut has_python_exec = false;
    let mut has_git_patch_test = false;
    for row in rows {
        match row?.as_str() {
            "python_exec" => has_python_exec = true,
            "git_patch_test" => has_git_patch_test = true,
            _ => {}
        }
    }
    Ok(has_python_exec && !has_git_patch_test)
}

pub fn validate_benchmark_tasks_with_options(
    conn: &Connection,
    benchmark_id: i64,
    run_execution_check: bool,
) -> Result<ValidateBenchmarkResponse> {
    if get_benchmark_row(conn, benchmark_id)?.is_none() {
        return Err(anyhow!("benchmark not found: {benchmark_id}"));
    }
    let tasks = get_full_tasks(conn, benchmark_id)?;
    let mut validated = 0usize;
    let mut failed = 0usize;
    for task in &tasks {
        let report = validate_task_with_options(task, run_execution_check);
        if report.passed {
            validated += 1;
        } else {
            failed += 1;
        }
        update_task_validation(conn, task.id, &report)?;
    }
    let detail = get_benchmark_detail(conn, benchmark_id)?
        .ok_or_else(|| anyhow!("benchmark disappeared"))?;
    Ok(ValidateBenchmarkResponse {
        benchmark_id,
        validated,
        failed_validation: failed,
        tasks: detail.tasks,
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

fn task_generation_schema(min_items: usize, max_items: usize) -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["tasks"],
        "properties": {
            "tasks": {
                "type": "array",
                "minItems": min_items,
                "maxItems": max_items,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": [
                        "title", "category", "difficulty", "prompt", "starter_code",
                        "constraints", "verification_type", "verification_spec", "reference_solution"
                    ],
                    "properties": {
                        "title": {"type": "string", "minLength": 1},
                        "category": {"type": "string", "minLength": 1},
                        "difficulty": {"type": "string", "enum": ["easy", "medium", "hard"]},
                        "prompt": {"type": "string", "minLength": 1},
                        "starter_code": {"type": "string"},
                        "constraints": {"type": "array", "items": {"type": "string"}},
                        "verification_type": {"type": "string", "enum": VALID_VERIFICATION_TYPES},
                        "verification_spec": {"type": "object"},
                        "reference_solution": {"type": "string", "minLength": 1}
                    }
                }
            }
        }
    })
}

fn benchmark_generation_system_prompt(schema: &Value) -> String {
    format!(
        "You design deterministic programming benchmark tasks for Palinex.\n\
IMPORTANT: Palinex verifiers do NOT execute code—they evaluate the candidate model's literal string, JSON, or numeric response directly against verification_spec.\n\
Rules for every task:\n\
1. Make each task a concrete evaluation problem whose expected answer is a literal string, JSON object/array, number, or code snippet matching one of the 6 verification_type contracts:\n\
   - \"json_compare\": reference_solution MUST be valid raw JSON (never Python/Rust source code). verification_spec MUST be {{\"expected\": <same JSON value>}}.\n\
   - \"json_schema\": reference_solution MUST be valid raw JSON matching the schema. verification_spec MUST be a JSON Schema object (e.g. {{\"type\":\"object\",\"required\":[...],\"properties\":{{...}}}}).\n\
   - \"exact_match\" or \"text_transform\": reference_solution is the exact expected output string. verification_spec MUST be {{\"expected\":\"...\",\"trim\":true}}.\n\
   - \"numeric_tolerance\": reference_solution is a numeric string (e.g. \"42.5\"). verification_spec MUST be {{\"expected\":42.5,\"epsilon\":0.01}}.\n\
   - \"regex_match\": reference_solution is a concrete code snippet or text matching all must_match patterns and avoiding must_not_match. verification_spec MUST be {{\"must_match\":[\"...\"],\"must_not_match\":[\"...\"]}}.\n\
2. NEVER emit Python `def ...` or full source code as reference_solution when verification_type is \"json_compare\" or \"json_schema\".\n\
3. starter_code may be empty or incomplete/broken starter text that MUST FAIL verification.\n\
4. NEVER leak reference_solution verbatim inside prompt or starter_code.\n\
Return only JSON matching this schema:\n{}",
        serde_json::to_string(schema).unwrap_or_else(|_| "{}".to_string())
    )
}

fn generated_to_new_task(
    generated: &GeneratedTask,
    origin: &str,
    source_session_id: Option<String>,
    language: Option<&str>,
    category_override: Option<&str>,
) -> NewBenchmarkTask {
    let mut constraints = generated.constraints.clone();
    if let Some(lang) = language {
        if !constraints
            .iter()
            .any(|c| c.to_lowercase().contains("language"))
        {
            constraints.push(format!("Language: {lang}"));
        }
    }
    let category = category_override
        .map(|s| s.to_string())
        .or_else(|| generated.category.clone());
    NewBenchmarkTask {
        title: generated.title.clone(),
        category,
        difficulty: Some(
            generated
                .difficulty
                .clone()
                .unwrap_or_else(|| "medium".to_string()),
        ),
        origin: Some(origin.to_string()),
        source_session_id,
        prompt: generated.prompt.clone(),
        starter_code: generated.starter_code.clone(),
        constraints_json: Some(constraints_to_json(&constraints)),
        verification_type: generated.verification_type.clone(),
        verification_spec_json: serde_json::to_string(&generated.verification_spec)
            .unwrap_or_else(|_| "{}".to_string()),
        reference_solution: Some(generated.reference_solution.clone()),
        validation_status: Some("draft".to_string()),
        validation_report_json: Some("{}".to_string()),
    }
}

fn persist_tasks_with_validation(
    conn: &Connection,
    benchmark_id: i64,
    inputs: Vec<NewBenchmarkTask>,
) -> Result<()> {
    let tx = conn.unchecked_transaction()?;
    for input in inputs {
        let report = validate_task_parts(
            &input.prompt,
            input.starter_code.as_deref(),
            &input.verification_type,
            &input.verification_spec_json,
            input.reference_solution.as_deref(),
        );
        let mut task = input;
        task.validation_status = Some(report.validation_status.clone());
        task.validation_report_json = Some(serde_json::to_string(&report)?);
        insert_task(&tx, benchmark_id, &task)?;
    }
    tx.commit()?;
    Ok(())
}

pub async fn generate_benchmark_nl(
    db: Arc<Mutex<Connection>>,
    backend: &dyn SemanticBackend,
    model: &str,
    req: &GenerateNlRequest,
    cancel: &CancellationToken,
) -> Result<BenchmarkDetail> {
    let description = req.description.trim();
    if description.is_empty() {
        return Err(anyhow!("description must not be empty"));
    }
    let count = req.count.unwrap_or(5).clamp(1, 20);
    let difficulty = req
        .difficulty
        .as_deref()
        .map(str::trim)
        .filter(|s| matches!(*s, "easy" | "medium" | "hard"))
        .unwrap_or("medium");
    let schema = task_generation_schema(count, count);
    let user_prompt = format!(
        "Create {} {} benchmark task(s) for this description:\n{}\nLanguage: {}\nCategory: {}\nReturn JSON only.",
        count,
        difficulty,
        description,
        req.language.as_deref().unwrap_or("any"),
        req.category.as_deref().unwrap_or("auto")
    );
    let request = CompletionRequest {
        model: model.to_string(),
        messages: vec![
            ChatMessage {
                role: "system".to_string(),
                content: benchmark_generation_system_prompt(&schema),
            },
            ChatMessage {
                role: "user".to_string(),
                content: user_prompt,
            },
        ],
        schema_name: "benchmark_task_generation".to_string(),
        schema,
        max_tokens: 4096,
        temperature: 0.2,
        task_key: "benchmark_generate_nl".to_string(),
        allowed_event_ids: Vec::new(),
    };
    let response = backend.complete(request, cancel).await?;
    let value = parse_model_json(&response.content)?;
    let parsed: GeneratedTasksResponse = serde_json::from_value(value)
        .map_err(|e| anyhow!("generated benchmark JSON does not match schema: {e}"))?;
    if parsed.tasks.is_empty() {
        return Err(anyhow!("model returned zero tasks"));
    }
    let tasks: Vec<NewBenchmarkTask> = parsed
        .tasks
        .iter()
        .map(|g| {
            generated_to_new_task(
                g,
                "synthetic",
                None,
                req.language.as_deref(),
                req.category.as_deref(),
            )
        })
        .collect();
    let name = req
        .name
        .clone()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| {
            let first = description.lines().next().unwrap_or_default();
            format!("Generated: {}", first.chars().take(60).collect::<String>())
        });
    let conn = db.lock().unwrap();
    let benchmark_id = create_benchmark(
        &conn,
        &NewBenchmark {
            name,
            description: Some(description.to_string()),
            version: Some("1".to_string()),
            origin: Some("synthetic".to_string()),
            language: req.language.clone(),
        },
    )?;
    persist_tasks_with_validation(&conn, benchmark_id, tasks)?;
    get_benchmark_detail(&conn, benchmark_id)?
        .ok_or_else(|| anyhow!("benchmark not found after insert"))
}

fn session_project_terms(conn: &Connection, project_id: Option<i64>) -> Vec<String> {
    let Some(pid) = project_id else {
        return Vec::new();
    };
    let row: Option<(String, Option<String>, String)> = conn
        .query_row(
            "SELECT name, git_remote, root_path FROM projects WHERE id = ?1",
            params![pid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
        .ok()
        .flatten();
    let Some((name, remote, root)) = row else {
        return Vec::new();
    };
    let generic = [
        "admin", "external", "desktop", "projects", "scratch", "test", "app", "code", "src",
        "repo", "local", "main", "tools", "project",
    ];
    let mut terms = Vec::new();
    if name.chars().count() >= 4 && !generic.contains(&name.to_lowercase().as_str()) {
        terms.push(name);
    }
    if let Some(r) = remote {
        if !r.trim().is_empty() {
            terms.push(r);
        }
    }
    let base = root
        .replace('\\', "/")
        .trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or("")
        .to_string();
    if base.chars().count() >= 4
        && !generic.contains(&base.to_lowercase().as_str())
        && !terms.iter().any(|t| t == &base)
    {
        terms.push(base);
    }
    terms
}

struct RedactedSessionEvidence {
    objective: String,
    redacted_evidence: Value,
    human_message_count: usize,
    error_count: usize,
}

fn extract_redacted_session_evidence(
    conn: &Connection,
    session_id: &str,
) -> Result<RedactedSessionEvidence> {
    let session: Option<(String, Option<i64>, Option<String>)> = conn
        .query_row(
            "SELECT source_name, project_id, title FROM sessions WHERE id = ?1",
            params![session_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((source_name, project_id, title)) = session else {
        return Err(anyhow!("session not found: {session_id}"));
    };
    let events: Vec<ClassifiedEvent> =
        load_classified_session_events(conn, session_id, &source_name)?;
    let terms = session_project_terms(conn, project_id);
    let mut redactor = Redactor::new(RedactionPolicy {
        sensitive_terms: terms,
        redact_all_urls: true,
        allow_high_risk_submission: false,
    });
    let mut human_messages = Vec::new();
    let mut interventions = Vec::new();
    let mut failures = Vec::new();
    let mut tests = Vec::new();
    for ev in &events {
        if ev.provenance == "human" && !ev.is_duplicate && !ev.content.trim().is_empty() {
            let text: String = ev.content.chars().take(800).collect();
            let redacted = redactor.redact(&text);
            human_messages.push(json!({"event_id": ev.event_id, "seq": ev.seq, "text": redacted}));
        }
        if (ev.provenance == "control_message"
            || matches!(
                ev.interaction_intent.as_str(),
                "correction" | "retry_instruction" | "requirement_change" | "rejection"
            ))
            && !ev.is_duplicate
            && !ev.content.trim().is_empty()
        {
            let text: String = ev.content.chars().take(400).collect();
            interventions.push(json!({
                "event_id": ev.event_id,
                "seq": ev.seq,
                "intent": ev.interaction_intent,
                "text": redactor.redact(&text),
            }));
        }
        if ev.is_error {
            let cat = classify_error_content(ev.tool_name.as_deref(), &ev.content);
            let text: String = ev.content.chars().take(500).collect();
            failures.push(json!({
                "event_id": ev.event_id,
                "seq": ev.seq,
                "category": cat,
                "text": redactor.redact(&text),
            }));
        }
        if ev.event_type == "tool_use"
            && crate::tasks::is_test_command(ev.tool_name.as_deref(), &ev.content)
        {
            let text: String = ev.content.chars().take(300).collect();
            tests.push(json!({
                "event_id": ev.event_id,
                "seq": ev.seq,
                "text": redactor.redact(&text),
            }));
        }
    }
    if human_messages.len() > 12 {
        human_messages.truncate(12);
    }
    if interventions.len() > 12 {
        interventions.truncate(12);
    }
    if failures.len() > 12 {
        failures.truncate(12);
    }
    if tests.len() > 8 {
        tests.truncate(8);
    }
    let objective = human_messages
        .first()
        .and_then(|v| v.get("text"))
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .or_else(|| {
            title.map(|t| {
                let trimmed: String = t.chars().take(300).collect();
                redactor.redact(&trimmed)
            })
        })
        .unwrap_or_else(|| "Derived task from historical session".to_string());
    let mut evidence = json!({
        "session_id": session_id,
        "objective": objective,
        "human_messages": human_messages,
        "interventions": interventions,
        "failures": failures,
        "test_commands": tests,
        "source": source_name,
    });
    redactor_redact_json(&mut redactor, &mut evidence);
    let human_message_count = human_messages.len();
    let error_count = failures.len();
    Ok(RedactedSessionEvidence {
        objective,
        redacted_evidence: evidence,
        human_message_count,
        error_count,
    })
}

fn redactor_redact_json(redactor: &mut Redactor, value: &mut Value) {
    redactor.redact_json(value);
}

pub async fn generate_benchmark_from_session(
    db: Arc<Mutex<Connection>>,
    backend: Option<&dyn SemanticBackend>,
    model: &str,
    req: &FromSessionRequest,
    cancel: &CancellationToken,
) -> Result<BenchmarkDetail> {
    let session_id = req.session_id.trim();
    if session_id.is_empty() {
        return Err(anyhow!("session_id must not be empty"));
    }
    let evidence = {
        let conn = db.lock().unwrap();
        extract_redacted_session_evidence(&conn, session_id)?
    };
    let name = req
        .name
        .clone()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| {
            format!(
                "Derived: {}",
                evidence.objective.chars().take(60).collect::<String>()
            )
        });
    let new_benchmark = NewBenchmark {
        name,
        description: Some(format!(
            "Derived from historical session {} ({} human messages, {} error events).",
            session_id, evidence.human_message_count, evidence.error_count
        )),
        version: Some("1".to_string()),
        origin: Some("derived".to_string()),
        language: req.language.clone(),
    };
    if let Some(backend) = backend {
        let schema = task_generation_schema(1, 1);
        let request = CompletionRequest {
            model: model.to_string(),
            messages: vec![
                ChatMessage {
                    role: "system".to_string(),
                    content: format!(
                        "You draft a self-contained programming benchmark task from redacted historical session evidence. Never include private paths, secrets, or references to the original session in the task prompt. Include a deterministic verifier spec and reference solution, and keep the reference solution out of the prompt.\nReturn only JSON matching this schema:\n{}",
                        serde_json::to_string(&schema).unwrap_or_else(|_| "{}".to_string())
                    ),
                },
                ChatMessage {
                    role: "user".to_string(),
                    content: format!(
                        "Draft one benchmark task from this redacted evidence:\n{}",
                        serde_json::to_string(&evidence.redacted_evidence)?
                    ),
                },
            ],
            schema_name: "benchmark_task_from_session".to_string(),
            schema,
            max_tokens: 4096,
            temperature: 0.2,
            task_key: format!("benchmark_from_session_{session_id}"),
            allowed_event_ids: Vec::new(),
        };
        let response = backend.complete(request, cancel).await?;
        let value = parse_model_json(&response.content)?;
        let parsed: GeneratedTasksResponse = serde_json::from_value(value)
            .map_err(|e| anyhow!("session-derived benchmark JSON does not match schema: {e}"))?;
        let Some(generated) = parsed.tasks.first() else {
            return Err(anyhow!("model returned zero tasks"));
        };
        let task = generated_to_new_task(
            generated,
            "derived",
            Some(session_id.to_string()),
            req.language.as_deref(),
            None,
        );
        let conn = db.lock().unwrap();
        let benchmark_id = create_benchmark(&conn, &new_benchmark)?;
        persist_tasks_with_validation(&conn, benchmark_id, vec![task])?;
        return get_benchmark_detail(&conn, benchmark_id)?
            .ok_or_else(|| anyhow!("benchmark not found after insert"));
    }

    // Deterministic local fallback when Fireworks is not configured: draft
    // only, no reference solution, clearly marked for review.
    let draft_prompt = format!(
        "Reconstruct a self-contained programming task from this redacted historical session. Do not expose secrets or private paths.\n\nObjective:\n{}\n\nObserved evidence (redacted):\n{}",
        evidence.objective,
        serde_json::to_string_pretty(&evidence.redacted_evidence)?
    );
    let title = format!(
        "Derived task: {}",
        evidence.objective.chars().take(70).collect::<String>()
    );
    let draft_report = json!({
        "passed": false,
        "validation_status": "draft",
        "reason": "No reference solution generated locally; configure Fireworks or edit/validate this task before use.",
        "redacted_evidence": evidence.redacted_evidence,
    });
    let task = NewBenchmarkTask {
        title,
        category: Some("other".to_string()),
        difficulty: Some("medium".to_string()),
        origin: Some("derived".to_string()),
        source_session_id: Some(session_id.to_string()),
        prompt: draft_prompt,
        starter_code: None,
        constraints_json: Some(constraints_to_json(&[
            "Derived from historical session; review before use".to_string(),
        ])),
        verification_type: "regex_match".to_string(),
        verification_spec_json: r#"{"must_match":[".+"],"must_not_match":[]}"#.to_string(),
        reference_solution: None,
        validation_status: Some("draft".to_string()),
        validation_report_json: Some(draft_report.to_string()),
    };
    let conn = db.lock().unwrap();
    let benchmark_id = create_benchmark(&conn, &new_benchmark)?;
    insert_task(&conn, benchmark_id, &task)?;
    get_benchmark_detail(&conn, benchmark_id)?
        .ok_or_else(|| anyhow!("benchmark not found after insert"))
}

pub fn export_benchmark(
    conn: &Connection,
    benchmark_id: i64,
    format: ExportFormat,
) -> Result<String> {
    let benchmark = get_benchmark_row(conn, benchmark_id)?
        .ok_or_else(|| anyhow!("benchmark not found: {benchmark_id}"))?;
    let tasks = get_full_tasks(conn, benchmark_id)?;
    let meta = PortableBenchmarkMeta {
        name: benchmark.name.clone(),
        description: benchmark.description.clone(),
        version: benchmark.version.clone(),
        origin: Some(benchmark.origin.clone()),
        language: benchmark.language.clone(),
    };
    let mut portable_tasks = Vec::new();
    let mut hidden_tests = Vec::new();
    for (idx, task) in tasks.iter().enumerate() {
        let task_ref = format!("t{idx}");
        portable_tasks.push(PortableTask {
            task_ref: task_ref.clone(),
            title: task.title.clone(),
            category: task.category.clone(),
            difficulty: task.difficulty.clone(),
            origin: Some(task.origin.clone()),
            source_session_id: task.source_session_id.clone(),
            prompt: task.prompt.clone(),
            starter_code: task.starter_code.clone(),
            constraints: parse_constraints_json(&task.constraints_json),
        });
        hidden_tests.push(PortableHiddenTest {
            task_ref,
            verification_type: task.verification_type.clone(),
            verification_spec: parse_json_value(&task.verification_spec_json),
            reference_solution: task.reference_solution.clone(),
            validation_status: Some(task.validation_status.clone()),
            validation_report: Some(parse_json_value(&task.validation_report_json)),
        });
    }
    match format {
        ExportFormat::Json => {
            let portable = PortableBenchmark {
                format: BENCHMARK_EXPORT_FORMAT.to_string(),
                benchmark: meta,
                tasks: portable_tasks,
                hidden_tests,
            };
            Ok(serde_json::to_string_pretty(&portable)?)
        }
        ExportFormat::Jsonl => {
            let mut lines = Vec::new();
            lines.push(serde_json::to_string(&json!({
                "type": "benchmark",
                "benchmark": meta,
            }))?);
            for task in &portable_tasks {
                lines.push(serde_json::to_string(&json!({
                    "type": "task",
                    "task": task,
                }))?);
            }
            for hidden in &hidden_tests {
                lines.push(serde_json::to_string(&json!({
                    "type": "hidden_test",
                    "hidden_test": hidden,
                }))?);
            }
            Ok(lines.join("\n") + "\n")
        }
    }
}

struct ParsedImportTask {
    task: PortableTask,
    hidden: PortableHiddenTest,
}

struct ParsedImport {
    meta: PortableBenchmarkMeta,
    tasks: Vec<ParsedImportTask>,
}

fn parse_portable_json(value: &Value) -> Result<ParsedImport> {
    let (meta_val, tasks_val, hidden_val) = if let Some(obj) = value.as_object() {
        let meta_val = obj
            .get("benchmark")
            .cloned()
            .unwrap_or_else(|| value.clone());
        let tasks_val = obj
            .get("tasks")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        let hidden_val = obj
            .get("hidden_tests")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        (meta_val, tasks_val, hidden_val)
    } else if let Some(arr) = value.as_array() {
        (
            json!({"name": "Imported benchmark"}),
            arr.clone(),
            Vec::new(),
        )
    } else {
        return Err(anyhow!("import JSON must be an object or array of tasks"));
    };
    let meta: PortableBenchmarkMeta =
        serde_json::from_value(meta_val).map_err(|e| anyhow!("invalid benchmark metadata: {e}"))?;
    let mut hidden_by_ref: std::collections::HashMap<String, PortableHiddenTest> =
        std::collections::HashMap::new();
    for h in hidden_val {
        let parsed: PortableHiddenTest =
            serde_json::from_value(h).map_err(|e| anyhow!("invalid hidden_test entry: {e}"))?;
        hidden_by_ref.insert(parsed.task_ref.clone(), parsed);
    }
    let mut tasks = Vec::new();
    for (idx, t) in tasks_val.into_iter().enumerate() {
        let task_ref = t
            .get("task_ref")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("t{idx}"));
        // Support flat task format with verification fields embedded.
        let embedded_hidden = if t.get("verification_type").is_some() {
            Some(PortableHiddenTest {
                task_ref: task_ref.clone(),
                verification_type: t
                    .get("verification_type")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                verification_spec: t
                    .get("verification_spec")
                    .cloned()
                    .or_else(|| {
                        t.get("verification_spec_json")
                            .and_then(|v| v.as_str())
                            .and_then(|s| serde_json::from_str(s).ok())
                    })
                    .unwrap_or_else(|| json!({})),
                reference_solution: t
                    .get("reference_solution")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                validation_status: t
                    .get("validation_status")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string()),
                validation_report: t.get("validation_report").cloned(),
            })
        } else {
            None
        };
        let task: PortableTask = serde_json::from_value(t)
            .map_err(|e| anyhow!("invalid task entry at index {idx}: {e}"))?;
        let hidden = hidden_by_ref
            .remove(&task.task_ref)
            .or(embedded_hidden)
            .ok_or_else(|| anyhow!("task '{}' has no matching hidden_test", task.task_ref))?;
        tasks.push(ParsedImportTask { task, hidden });
    }
    if tasks.is_empty() {
        return Err(anyhow!("import contains zero tasks"));
    }
    Ok(ParsedImport { meta, tasks })
}

fn parse_portable_jsonl(content: &str) -> Result<ParsedImport> {
    let mut meta: Option<PortableBenchmarkMeta> = None;
    let mut tasks: Vec<PortableTask> = Vec::new();
    let mut hidden: Vec<PortableHiddenTest> = Vec::new();
    for (line_no, line) in content.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(trimmed)
            .with_context(|| format!("invalid JSONL line {}", line_no + 1))?;
        match value.get("type").and_then(|v| v.as_str()) {
            Some("benchmark") => {
                let b = value.get("benchmark").cloned().unwrap_or(Value::Null);
                meta = Some(
                    serde_json::from_value(b)
                        .map_err(|e| anyhow!("invalid benchmark line: {e}"))?,
                );
            }
            Some("task") => {
                let t = value.get("task").cloned().unwrap_or(value.clone());
                let parsed: PortableTask = serde_json::from_value(t)
                    .map_err(|e| anyhow!("invalid task line {}: {e}", line_no + 1))?;
                tasks.push(parsed);
            }
            Some("hidden_test") => {
                let h = value.get("hidden_test").cloned().unwrap_or(value.clone());
                let parsed: PortableHiddenTest = serde_json::from_value(h)
                    .map_err(|e| anyhow!("invalid hidden_test line {}: {e}", line_no + 1))?;
                hidden.push(parsed);
            }
            _ => {
                // Support a flat JSONL task line (embedded hidden fields).
                if value.get("prompt").is_some() {
                    let task_ref = value
                        .get("task_ref")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| format!("t{}", tasks.len()));
                    let hidden_test = PortableHiddenTest {
                        task_ref: task_ref.clone(),
                        verification_type: value
                            .get("verification_type")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string(),
                        verification_spec: value
                            .get("verification_spec")
                            .cloned()
                            .unwrap_or_else(|| json!({})),
                        reference_solution: value
                            .get("reference_solution")
                            .and_then(|v| v.as_str())
                            .map(|s| s.to_string()),
                        validation_status: None,
                        validation_report: None,
                    };
                    let parsed: PortableTask = serde_json::from_value(value)
                        .map_err(|e| anyhow!("invalid flat task line {}: {e}", line_no + 1))?;
                    tasks.push(PortableTask {
                        task_ref: task_ref.clone(),
                        ..parsed
                    });
                    hidden.push(hidden_test);
                } else {
                    return Err(anyhow!("unknown JSONL line type at line {}", line_no + 1));
                }
            }
        }
    }
    let meta = meta.unwrap_or(PortableBenchmarkMeta {
        name: "Imported benchmark".to_string(),
        description: None,
        version: "1".to_string(),
        origin: Some("imported".to_string()),
        language: None,
    });
    if tasks.is_empty() {
        return Err(anyhow!("JSONL import contains zero tasks"));
    }
    let mut hidden_map: std::collections::HashMap<String, PortableHiddenTest> = hidden
        .into_iter()
        .map(|h| (h.task_ref.clone(), h))
        .collect();
    let mut parsed_tasks = Vec::new();
    for t in tasks {
        let h = hidden_map
            .remove(&t.task_ref)
            .ok_or_else(|| anyhow!("task '{}' has no matching hidden_test", t.task_ref))?;
        parsed_tasks.push(ParsedImportTask { task: t, hidden: h });
    }
    Ok(ParsedImport {
        meta,
        tasks: parsed_tasks,
    })
}

pub fn import_benchmark(
    conn: &Connection,
    content: &str,
    format_hint: Option<&str>,
) -> Result<BenchmarkDetail> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return Err(anyhow!("import content must not be empty"));
    }
    let prefer_jsonl = format_hint
        .map(|f| matches!(f.to_ascii_lowercase().as_str(), "jsonl" | "ndjson"))
        .unwrap_or(false)
        || (trimmed.lines().count() > 1
            && trimmed
                .lines()
                .next()
                .map(|l| l.contains("\"type\""))
                .unwrap_or(false));
    let parsed = if prefer_jsonl {
        parse_portable_jsonl(trimmed).or_else(|jsonl_err| {
            let value: Value = serde_json::from_str(trimmed)?;
            parse_portable_json(&value).map_err(|_| jsonl_err)
        })?
    } else {
        match serde_json::from_str::<Value>(trimmed) {
            Ok(value) => parse_portable_json(&value)?,
            Err(json_err) => parse_portable_jsonl(trimmed)
                .map_err(|_| anyhow!("import is neither valid JSON nor valid JSONL: {json_err}"))?,
        }
    };
    let meta = parsed.meta;
    let name = if meta.name.trim().is_empty() {
        "Imported benchmark".to_string()
    } else {
        meta.name.trim().to_string()
    };
    let origin = normalize_origin(meta.origin.as_deref(), "imported");
    validate_origin(&origin)?;
    let tx = conn.unchecked_transaction()?;
    let benchmark_id = create_benchmark(
        &tx,
        &NewBenchmark {
            name,
            description: meta.description,
            version: Some(meta.version),
            origin: Some(origin),
            language: meta.language,
        },
    )?;
    for item in parsed.tasks {
        let task_origin = normalize_origin(item.task.origin.as_deref(), "imported");
        let spec_json = serde_json::to_string(&item.hidden.verification_spec)?;
        validate_verification_type(&item.hidden.verification_type)?;
        let report = validate_task_parts(
            &item.task.prompt,
            item.task.starter_code.as_deref(),
            &item.hidden.verification_type,
            &spec_json,
            item.hidden.reference_solution.as_deref(),
        );
        let new_task = NewBenchmarkTask {
            title: item.task.title,
            category: item.task.category,
            difficulty: item.task.difficulty,
            origin: Some(task_origin),
            source_session_id: item.task.source_session_id,
            prompt: item.task.prompt,
            starter_code: item.task.starter_code,
            constraints_json: Some(constraints_to_json(&item.task.constraints)),
            verification_type: item.hidden.verification_type,
            verification_spec_json: spec_json,
            reference_solution: item.hidden.reference_solution,
            validation_status: Some(report.validation_status.clone()),
            validation_report_json: Some(serde_json::to_string(&report)?),
        };
        insert_task(&tx, benchmark_id, &new_task)?;
    }
    tx.commit()?;
    get_benchmark_detail(conn, benchmark_id)?.ok_or_else(|| anyhow!("imported benchmark not found"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::benchmarks::schema::*;

    use crate::inference::{CompletionResponse, TokenUsage};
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

    fn sample_benchmark(conn: &Connection) -> i64 {
        let id = create_benchmark(
            conn,
            &NewBenchmark {
                name: "Sample".to_string(),
                description: Some("Synthetic test benchmark".to_string()),
                version: Some("1".to_string()),
                origin: Some("synthetic".to_string()),
                language: Some("Python".to_string()),
            },
        )
        .unwrap();
        insert_task(
            conn,
            id,
            &NewBenchmarkTask {
                title: "Return 42".to_string(),
                category: Some("feature_dev".to_string()),
                difficulty: Some("easy".to_string()),
                origin: Some("synthetic".to_string()),
                source_session_id: None,
                prompt: "Write a function that returns 42.".to_string(),
                starter_code: Some("def answer():\n    return 0\n".to_string()),
                constraints_json: Some(r#"["No imports"]"#.to_string()),
                verification_type: "numeric_tolerance".to_string(),
                verification_spec_json: r#"{"expected":42,"epsilon":0.01}"#.to_string(),
                reference_solution: Some("42".to_string()),
                validation_status: None,
                validation_report_json: None,
            },
        )
        .unwrap();
        insert_task(
            conn,
            id,
            &NewBenchmarkTask {
                title: "JSON object".to_string(),
                category: Some("bug_fix_debug".to_string()),
                difficulty: Some("medium".to_string()),
                origin: Some("synthetic".to_string()),
                source_session_id: None,
                prompt: "Return JSON with keys name and count.".to_string(),
                starter_code: Some("{}".to_string()),
                constraints_json: Some("[]".to_string()),
                verification_type: "json_schema".to_string(),
                verification_spec_json: r#"{"type":"object","required":["name","count"],"properties":{"name":{"type":"string"},"count":{"type":"integer"}}}"#.to_string(),
                reference_solution: Some(r#"{"name":"ok","count":1}"#.to_string()),
                validation_status: None,
                validation_report_json: None,
            },
        )
        .unwrap();
        id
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
    fn validation_updates_tasks_and_json_jsonl_round_trip() {
        let conn = test_db();
        let id = sample_benchmark(&conn);
        let validated = validate_benchmark_tasks(&conn, id).unwrap();
        assert_eq!(validated.validated, 2);
        assert_eq!(validated.failed_validation, 0);
        assert!(validated
            .tasks
            .iter()
            .all(|t| t.validation_status == "validated"));

        let json_export = export_benchmark(&conn, id, ExportFormat::Json).unwrap();
        let portable: Value = serde_json::from_str(&json_export).unwrap();
        assert_eq!(portable["format"], BENCHMARK_EXPORT_FORMAT);
        assert!(!port_tasks_have_hidden(&portable));
        let imported = import_benchmark(&conn, &json_export, Some("json")).unwrap();
        assert_eq!(imported.tasks.len(), 2);
        assert_eq!(imported.hidden_tests.len(), 2);
        assert!(imported
            .tasks
            .iter()
            .all(|t| t.validation_status == "validated"));
        let hidden = &imported.hidden_tests[0];
        assert!(hidden.verification_spec_json.contains("42"));
        assert_eq!(hidden.reference_solution.as_deref(), Some("42"));

        let jsonl_export = export_benchmark(&conn, id, ExportFormat::Jsonl).unwrap();
        for line in jsonl_export
            .lines()
            .filter(|l| l.contains("\"type\":\"task\""))
        {
            assert!(!line.contains("reference_solution"));
            assert!(!line.contains("verification_spec"));
        }
        let imported_jsonl = import_benchmark(&conn, &jsonl_export, Some("jsonl")).unwrap();
        assert_eq!(imported_jsonl.tasks.len(), 2);
        assert_eq!(imported_jsonl.tasks[0].title, "Return 42");
        assert_eq!(
            imported_jsonl.hidden_tests[1].verification_type,
            "json_schema"
        );
    }

    #[test]
    fn python_exec_only_benchmark_requires_execution_check() {
        let conn = test_db();
        let id = create_benchmark(
            &conn,
            &NewBenchmark {
                name: "PyExec".to_string(),
                description: None,
                version: Some("1".to_string()),
                origin: Some("synthetic".to_string()),
                language: Some("Python".to_string()),
            },
        )
        .unwrap();
        conn.execute(
            "INSERT INTO benchmark_tasks (benchmark_id, title, category, origin, prompt, verification_type, verification_spec_json, validation_status, created_at)
             VALUES (?1, 't', 'c', 'synthetic', 'p', 'python_exec', '{}', 'draft', '2026-01-01T00:00:00Z')",
            params![id],
        )
        .unwrap();
        assert!(benchmark_requires_execution_check(&conn, id).unwrap());
        conn.execute(
            "INSERT INTO benchmark_tasks (benchmark_id, title, category, origin, prompt, verification_type, verification_spec_json, validation_status, created_at)
             VALUES (?1, 't2', 'c', 'synthetic', 'p', 'git_patch_test', '{}', 'draft', '2026-01-01T00:00:00Z')",
            params![id],
        )
        .unwrap();
        assert!(!benchmark_requires_execution_check(&conn, id).unwrap());
        assert!(benchmark_requires_execution_check(&conn, 99999).is_err());
    }

    fn port_tasks_have_hidden(value: &Value) -> bool {
        value["tasks"]
            .as_array()
            .map(|arr| {
                arr.iter().any(|t| {
                    t.get("reference_solution").is_some() || t.get("verification_spec").is_some()
                })
            })
            .unwrap_or(false)
    }

    #[tokio::test]
    async fn natural_language_generation_and_session_derivation_work() {
        let db = Arc::new(Mutex::new(test_db()));
        let generated = json!({
            "tasks": [{
                "title": "Return 7",
                "category": "feature_dev",
                "difficulty": "easy",
                "prompt": "Write a function that returns 7.",
                "starter_code": "def answer():\n    return 0\n",
                "constraints": ["No imports"],
                "verification_type": "numeric_tolerance",
                "verification_spec": {"expected": 7, "epsilon": 0.001},
                "reference_solution": "7"
            }]
        })
        .to_string();
        let backend = StaticBackend { content: generated };
        let req = GenerateNlRequest {
            description: "Basic arithmetic".to_string(),
            count: Some(1),
            difficulty: Some("easy".to_string()),
            language: Some("Python".to_string()),
            category: Some("feature_dev".to_string()),
            name: Some("NL benchmark".to_string()),
        };
        let detail = generate_benchmark_nl(
            db.clone(),
            &backend,
            "mock",
            &req,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(detail.benchmark.origin, "synthetic");
        assert_eq!(detail.tasks.len(), 1);
        assert_eq!(detail.tasks[0].validation_status, "validated");

        // Session-derived benchmark with redaction.
        {
            let conn = db.lock().unwrap();
            conn.execute(
                "INSERT INTO projects (id,name,root_path,git_remote,created_at,updated_at) VALUES (1,'SyntheticProj','C:\\Users\\Alice\\proj','git@example.invalid:org/proj.git','2026-01-01','2026-01-01')",
                [],
            ).unwrap();
            conn.execute(
                "INSERT INTO sessions (id,source_name,project_id,title,primary_model,started_at) VALUES ('sess1','claude_code',1,'Fix parser','mock','2026-07-01T10:00:00Z')",
                [],
            ).unwrap();
            conn.execute(
                "INSERT INTO events (id,session_id,seq,timestamp,role,event_type,content,tool_name,is_error) VALUES
                 (1,'sess1',1,'2026-07-01T10:00:00Z','user','message','Fix parser with API_KEY=sk-synthetic1234567890abcdef email dev@example.com path C:\\Users\\Alice\\secret\\x.py',NULL,0),
                 (2,'sess1',2,'2026-07-01T10:01:00Z','assistant','tool_use','{\"command\":\"pytest\"}','Bash',0),
                 (3,'sess1',3,'2026-07-01T10:02:00Z','tool','tool_result','Exit code 1\\nFAILED tests/test_parser.py',NULL,1)",
                [],
            ).unwrap();
        }
        let session_backend = StaticBackend {
            content: json!({"tasks":[{
                "title": "Parser edge case",
                "category": "bug_fix_debug",
                "difficulty": "medium",
                "prompt": "Fix parser handling of empty input.",
                "starter_code": "def parse(s):\n    return s.split()\n",
                "constraints": [],
                "verification_type": "exact_match",
                "verification_spec": {"expected": "[]"},
                "reference_solution": "[]"
            }]})
            .to_string(),
        };
        let session_req = FromSessionRequest {
            session_id: "sess1".to_string(),
            name: Some("Derived benchmark".to_string()),
            language: Some("Python".to_string()),
        };
        let derived = generate_benchmark_from_session(
            db.clone(),
            Some(&session_backend),
            "mock",
            &session_req,
            &CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(derived.benchmark.origin, "derived");
        assert_eq!(derived.tasks[0].source_session_id.as_deref(), Some("sess1"));
        assert_eq!(derived.tasks[0].origin, "derived");
        assert_eq!(derived.tasks[0].validation_status, "validated");
    }
}
