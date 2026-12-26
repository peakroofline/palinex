//! Synthetic answers only. Nothing here starts a run, a job or a model call.

use std::collections::HashMap;

use serde_json::{Value, json};

use crate::data::{BenchDetail, Harness, HiddenTest, Providers, RunDetail, RunRow};
use crate::logic::*;

fn run(status: &str, results: Value) -> RunDetail {
    serde_json::from_value(json!({
        "run": { "id": 1, "benchmark_id": 1, "status": status, "models": ["p/a", "p/b"], "attempts_per_task": 1, "total_requests": 4, "completed_requests": 4, "estimated_cost_usd": null },
        "tasks": [{ "id": 1, "title": "One" }, { "id": 2, "title": "Two" }],
        "matrix": [{ "task_id": 1, "model": "p/b", "attempts": 1, "passed": 1 }],
        "results": results,
    })).unwrap()
}

fn answer(task: i64, model: &str, status: &str, ms: f64, cost: f64) -> Value {
    json!({ "id": task, "task_id": task, "model": model, "attempt": 1, "status": status, "latency_ms": ms, "cost_usd": cost, "verifier_output_json": "{\"passed\":true}" })
}

#[test]
fn a_result_names_the_model_that_passed_most() {
    let d = run(
        "completed",
        json!([
            answer(1, "p/a", "passed", 2000.0, 0.02),
            answer(2, "p/a", "passed", 2000.0, 0.02),
            answer(1, "p/b", "passed", 1000.0, 0.01),
            answer(2, "p/b", "failed", 1000.0, 0.01),
        ]),
    );
    assert_eq!(d.verdict.pick, "p/a");
    assert!(
        d.verdict.headline.contains("2 of 2"),
        "{}",
        d.verdict.headline
    );
    let (a, b) = (
        d.summary.iter().find(|m| m.model == "p/a").unwrap(),
        d.summary.iter().find(|m| m.model == "p/b").unwrap(),
    );
    assert_eq!((a.passed, a.runs, b.passed, b.runs), (2, 2, 1, 2));
    assert!(a.rate.best && !b.rate.best && b.cost.best && b.seconds.best);
    // Cells follow the order of the models, and a missing one stays empty.
    assert!(
        d.cells[0][0].is_none()
            && d.cells[0][1].is_some()
            && d.cells[1].iter().all(Option::is_none)
    );
    assert_eq!(d.results[0].verifier_output_json.0["passed"], true);
}

#[test]
fn a_live_run_has_one_square_for_each_answer() {
    let d = run(
        "running",
        json!([
            answer(1, "p/a", "passed", 1.0, 0.0),
            answer(1, "p/b", "failed", 1.0, 0.0)
        ]),
    );
    assert!(d.is_running());
    // One request at a time: the first open answer is the running one.
    assert_eq!(d.lanes[0].squares, [Square::Passed, Square::Running]);
    assert_eq!(d.lanes[1].squares, [Square::Failed, Square::Pending]);
}

#[test]
fn a_run_asks_before_it_starts_programs() {
    let agent = vec!["claude-code:opus".to_string()];
    let api = vec!["p/a".to_string()];
    assert!(needs_local_exec(Tasks::Python, &api, None, &[]));
    assert!(needs_local_exec(
        Tasks::Set(1),
        &agent,
        Some(&BenchDetail::default()),
        &[]
    ));
    assert!(!needs_local_exec(
        Tasks::Set(1),
        &api,
        Some(&BenchDetail::default()),
        &[]
    ));
    let test = HiddenTest {
        verification_type: "python_exec".into(),
        ..HiddenTest::default()
    };
    assert!(needs_local_exec(
        Tasks::Set(1),
        &api,
        Some(&BenchDetail {
            hidden_tests: vec![test],
            ..BenchDetail::default()
        }),
        &[]
    ));
    assert_eq!(press(false, false, true, false), Press::AskFirst);
    assert_eq!(press(false, false, true, true), Press::Go);
    assert_eq!(press(true, false, false, true), Press::Nothing);
    assert_eq!(press(false, true, false, true), Press::Nothing);
}

#[test]
fn the_line_beside_the_button_says_why_or_how_much() {
    let plan = Plan {
        any_provider: true,
        tasks: 5,
        models: 3,
        attempts: 1,
        limit: Some(2.0),
        ..Plan::default()
    };
    assert_eq!(run_summary(&plan), "15 requests · stops at $2.00");
    assert_eq!(
        run_summary(&Plan {
            context: true,
            limit: Some(0.0),
            ..plan
        }),
        "30 requests · no cost limit"
    );
    assert_eq!(
        run_summary(&Plan { models: 0, ..plan }),
        "Choose at least one agent or model."
    );
    assert_eq!(
        run_summary(&Plan {
            any_provider: false,
            ..plan
        }),
        "Choose an agent or connect a provider in step 2 first."
    );
    assert!(
        run_summary(&Plan {
            scanning: true,
            ..plan
        })
        .starts_with("Palinex is reading your history.")
    );
}

#[test]
fn a_run_sends_its_limits_and_the_permission() {
    let models = vec!["p/a".to_string()];
    let s = Settings {
        attempts: Some(2.0),
        limit: Some(1.5),
        longest: Some(4096.0),
        at_once: Some(4.0),
        ..Settings::default()
    };
    let body = run_body(7, &models, None, &s);
    assert_eq!(
        (
            &body["benchmark_id"],
            &body["spend_limit_usd"],
            &body["allow_local_exec"]
        ),
        (&json!(7), &json!(1.5), &json!(false))
    );
    assert_eq!(
        (&body["execution_mode"], &body["max_turns"]),
        (&json!("patch"), &json!(8))
    );
    let ab = run_body(
        7,
        &models,
        Some(3),
        &Settings {
            limit: Some(0.0),
            ..s
        },
    );
    assert_eq!(
        (&ab["artifact_id"], &ab["spend_limit_usd"]),
        (&json!(3), &Value::Null)
    );
    assert!(ab.get("execution_mode").is_none());
}

#[test]
fn the_newest_run_that_compares_shows_first() {
    let row = |id, models: &[&str], status: &str| RunRow {
        id,
        models: models.iter().map(|m| m.to_string()).collect(),
        status: status.into(),
        completed_requests: 1,
        ..RunRow::default()
    };
    let runs = [
        row(4, &["a", "b"], "running"),
        row(3, &["a"], "completed"),
        row(2, &["a", "b"], "completed"),
    ];
    assert_eq!(run_to_show(&runs).map(|r| r.id), Some(2));
    assert_eq!(run_to_show(&runs[..2]).map(|r| r.id), Some(3));
    assert!(run_to_show(&runs[..1]).is_none());
}

#[test]
fn a_model_id_is_added_only_when_it_is_complete() {
    let harnesses: Vec<Harness> = serde_json::from_value(json!([{ "id": "claude-code", "name": "Claude Code", "models": [{ "id": "claude-code:opus", "sessions": 3 }] }])).unwrap();
    let pool = model_pool(&harnesses, &Providers::default(), &[], "");
    assert!(pool.iter().any(|c| c.id == "claude-code:opus"));
    assert_eq!(
        models_to_add("opus", &pool, false),
        Ok(Some(vec!["claude-code:opus".into()]))
    );
    assert!(models_to_add("nothing like it", &pool, false).is_err());
}

#[test]
fn a_set_goes_out_as_lines_and_edits_keep_its_hidden_tests() {
    let set = json!({ "benchmark": { "id": 1, "name": "N" }, "tasks": [{ "id": 5, "title": "T" }], "hidden_tests": [{ "task_id": 5, "verification_type": "exact" }] });
    let text = as_jsonl(&set);
    let lines: Vec<Value> = text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(
        lines
            .iter()
            .map(|l| l["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["benchmark", "task", "hidden_test"]
    );
    assert_eq!(lines[1]["task"]["title"], "T");
    let detail: BenchDetail = serde_json::from_value(set).unwrap();
    let edits = HashMap::from([(
        5,
        Edited {
            title: "New".into(),
            constraints: "one\n\ntwo".into(),
            ..Edited::default()
        },
    )]);
    let out = edited_set(&detail, &edits);
    assert_eq!(out["tasks"][0]["title"], "New");
    assert_eq!(out["hidden_tests"][0]["verification_type"], "exact");
}

#[test]
fn an_environment_fills_the_form() {
    let (name, language, text) = prefill(
        &json!({ "name": "Fix", "language": "Rust", "verify_cmd": "cargo test", "benchmark_task_draft": { "objective": "Repair it" } }),
    );
    assert_eq!((&*name, &*language), ("Fix", "Rust"));
    assert_eq!(
        text,
        "Objective: Repair it\nLanguage: Rust\nVerify command: cargo test"
    );
    assert_eq!(prefill(&json!({})).0, "Environment benchmark");
}
