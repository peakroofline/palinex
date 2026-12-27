//! Pictures of the four tabs. No scene starts a run, a mining job or a model
//! call: the running test is made by hand.

use px_compare::{Compare, Then};
use px_ui::route::CompareTab;
use px_ui::{App, Route};
use serde_json::json;

fn go(app: &mut App, tab: CompareTab) {
    app.route = Route::Compare(tab);
}

fn result(app: &mut App) {
    go(app, CompareTab::Run);
    px_compare::open_run(app, 2);
}

fn running(app: &mut App) {
    go(app, CompareTab::Run);
    let models = [
        "claude-code:opus",
        "codex:gpt-5",
        "accounts/fireworks/models/glm-4p6",
    ];
    let mut results = Vec::new();
    let mut matrix = Vec::new();
    for (m, model) in models.iter().enumerate() {
        for task in 1..=6 - m as i64 {
            let status = if task == 6 - m as i64 {
                "running"
            } else if (task + m as i64) % 4 == 0 {
                "failed"
            } else {
                "passed"
            };
            let done = i64::from(status != "running");
            if done == 1 {
                results.push(json!({ "id": results.len(), "task_id": task, "model": model, "attempt": 1, "status": status, "latency_ms": 4200.0 * done as f64, "cost_usd": 0.012 * done as f64 }));
            }
            matrix.push(json!({ "task_id": task, "model": model, "attempts": done, "passed": i64::from(status == "passed"), "running": 1 - done, "cost_usd": 0.012 * done as f64 }));
        }
    }
    px_compare::show_run(
        app,
        json!({
            "run": { "id": 9, "benchmark_id": 1, "status": "running", "models": models, "attempts_per_task": 1, "concurrency": 3, "total_requests": 18, "completed_requests": 12, "estimated_cost_usd": 0.144, "created_at": "2026-12-21T10:00:00Z" },
            "progress_percent": 66.7, "results": results, "matrix": matrix,
            "tasks": (1..=6).map(|i| json!({ "id": i, "title": format!("Task {i}"), "category": "bug_fix", "difficulty": "medium" })).collect::<Vec<_>>(),
        }),
    );
    app.slot_mut::<Compare>().run.each_task = true;
}

fn main() {
    px_ui::preview::run(
        px_compare::view,
        &[
            ("run", |app| go(app, CompareTab::Run)),
            ("result", |app| {
                result(app);
                app.slot_mut::<Compare>().run.each_task = true;
            }),
            ("answer", |app| {
                result(app);
                app.slot_mut::<Compare>().run.cell = std::env::var("PX_CELL").ok().and_then(|c| {
                    Some((
                        c.split_once('|')?.0.parse().ok()?,
                        c.split_once('|')?.1.to_string(),
                    ))
                });
            }),
            ("models", |app| {
                go(app, CompareTab::Run);
                let run = &mut app.slot_mut::<Compare>().run;
                run.picking = true;
                run.advanced = true;
            }),
            ("ask", |app| {
                go(app, CompareTab::Run);
                app.slot_mut::<Compare>().ask = Some(Then::Test);
            }),
            ("running", running),
            ("context", |app| {
                go(app, CompareTab::Run);
                app.slot_mut::<Compare>().run.context = true;
            }),
            ("results", |app| go(app, CompareTab::Results)),
            ("advisor", |app| {
                go(app, CompareTab::Results);
                app.slot_mut::<Compare>().results.advisor_open = true;
            }),
            ("past", |app| {
                go(app, CompareTab::Results);
                app.slot_mut::<Compare>().results.past_runs = true;
            }),
            ("sets", |app| {
                go(app, CompareTab::Sets);
                px_compare::open_set(app, 1);
                app.slot_mut::<Compare>().sets.more = true;
            }),
            ("create", |app| {
                go(app, CompareTab::Sets);
                app.slot_mut::<Compare>().sets.creating = Some(2);
            }),
            ("session", |app| {
                go(app, CompareTab::Sets);
                app.slot_mut::<Compare>().sets.creating = Some(3);
            }),
            ("replay", |app| go(app, CompareTab::Replay)),
            ("env", |app| {
                go(app, CompareTab::Replay);
                px_compare::open_env(app, 1);
            }),
        ],
    );
}
