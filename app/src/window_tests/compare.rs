//! Task sets in Compare: import, export, edit and check.

use px_ui::Route;
use px_ui::route::CompareTab;
use serde_json::{Value, json};

use super::{Data, Palinex};

const FIELD: &str = "Benchmark JSON or JSONL";
const CREATED: &str = "Created benchmark \"Greeting tests\" with 1 task.";
/// The name of a card is its title and its text.
const IMPORT: &str = "Import a file. JSON or JSONL";
const ASKS: &str = "Run model-written code on this computer?";

/// A set with one task. The task is good when `solution` is "hello".
fn greeting(solution: &str) -> Value {
    json!({
        "format": "palinex-benchmark-v1",
        "benchmark": { "name": "Greeting tests", "version": "1", "origin": "imported" },
        "tasks": [{
            "task_ref": "one",
            "title": "Say hello",
            "category": "other",
            "difficulty": "easy",
            "prompt": "Return the lowercase English word that people say when they meet.",
            "starter_code": null,
            "constraints": ["Return one word."],
        }],
        "hidden_tests": [{
            "task_ref": "one",
            "verification_type": "exact_match",
            "verification_spec": { "expected": "hello", "trim": true },
            "reference_solution": solution,
        }],
    })
}

/// The same set as lines, as "Export JSONL" writes it.
fn greeting_lines() -> String {
    let set = greeting("hello");
    let lines = [
        json!({ "type": "benchmark", "benchmark": set["benchmark"] }),
        json!({ "type": "task", "task": set["tasks"][0] }),
        json!({ "type": "hidden_test", "hidden_test": set["hidden_tests"][0] }),
    ];
    lines.map(|line| line.to_string()).join("\n")
}

/// Compare, with the form that imports a set.
fn import_form() -> Palinex {
    let mut palinex = Palinex::open(Data::Empty);
    palinex.go(Route::Compare(CompareTab::Sets));
    palinex.must_see("No task sets yet");
    palinex.click("button", "New task set");
    palinex.click("button", IMPORT);
    palinex
}

/// Compare, with the imported set open and its tools in view.
fn with_set(set: &Value) -> Palinex {
    let mut palinex = import_form();
    palinex.write(FIELD, &set.to_string());
    palinex.click("button", "Import benchmark");
    palinex.must_see(CREATED);
    palinex.click("button", "More");
    palinex
}

/// Compare, with a set of the synthetic data open and its tools in view.
fn with_seeded_set() -> Palinex {
    let mut palinex = Palinex::open(Data::Full);
    palinex.go(Route::Compare(CompareTab::Sets));
    palinex.click("button", "Python & JSON Core Evaluation");
    palinex.must_see("Exponential Backoff Sequence");
    palinex.click("button", "More");
    palinex
}

#[test]
fn a_file_becomes_a_task_set() {
    for (name, text) in [
        ("set.json", greeting("hello").to_string()),
        ("set.jsonl", greeting_lines()),
    ] {
        let mut palinex = import_form();
        let file = palinex.folder.join(name);
        std::fs::write(&file, text).unwrap();
        palinex.click("button", "Choose a file…");
        palinex.rt.resolve_file_dialog(Some(file)).unwrap();
        palinex.wait_for("the text of the file", |p| p.sees("Say hello"));
        // The user reads the file first. Only the button imports it.
        assert!(palinex.calls.sent("POST").is_empty());
        palinex.click("button", "Import benchmark");
        palinex.must_see(CREATED);
        palinex.must_see("Say hello");

        let mut palinex = palinex.restart();
        palinex.go(Route::Compare(CompareTab::Sets));
        assert!(palinex.has("button", "Greeting tests"));
    }
}

#[test]
fn no_file_imports_nothing() {
    let mut palinex = import_form();
    palinex.click("button", "Choose a file…");
    palinex.rt.resolve_file_dialog(None).unwrap();
    palinex.settle();
    palinex.must_see("Choose a file…");
    palinex.must_not_see("Could not");

    palinex.click("button", "Choose a file…");
    let missing = palinex.folder.join("missing.json");
    palinex.rt.resolve_file_dialog(Some(missing)).unwrap();
    palinex.wait_for("the error", |p| p.sees("Could not read the file: "));
    assert!(palinex.calls.sent("POST").is_empty());
}

#[test]
fn a_bad_import_shows_why_and_keeps_the_text() {
    let mut palinex = import_form();
    palinex.write(FIELD, "this is not a task set");
    palinex.click("button", "Import benchmark");
    palinex.must_see("import is neither valid JSON nor valid JSONL");
    palinex.must_see("this is not a task set");
    palinex.go(Route::Home);
    let mut palinex = palinex.restart();
    palinex.go(Route::Compare(CompareTab::Sets));
    palinex.must_see("No task sets yet");
}

#[test]
fn an_exported_set_can_be_imported_again() {
    for (button, name) in [("Export JSON", "out.json"), ("Export JSONL", "out.jsonl")] {
        let mut palinex = with_seeded_set();
        let file = palinex.folder.join(name);
        palinex.click("button", button);
        palinex.rt.resolve_file_dialog(Some(file.clone())).unwrap();
        palinex.wait_for("the saved file", |p| {
            p.sees(&format!("Saved to {}.", file.display()))
        });
        let text = std::fs::read_to_string(&file).unwrap();
        if button == "Export JSON" {
            let set: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(set["tasks"].as_array().unwrap().len(), 3);
        } else {
            // The set, its three tasks and their three tests.
            assert_eq!(text.lines().count(), 7);
        }

        let mut other = {
            drop(palinex);
            import_form()
        };
        other.write(FIELD, &text);
        other.click("button", "Import benchmark");
        other.must_see("Created benchmark \"Python & JSON Core Evaluation\" with 3 tasks.");
        for title in [
            "Exponential Backoff Sequence",
            "Normalized Billing Summary JSON",
            "Prompt Cache Savings Ratio",
        ] {
            other.must_see(title);
        }
    }
}

#[test]
fn an_export_without_a_file_writes_nothing() {
    let mut palinex = with_seeded_set();
    palinex.click("button", "Export JSON");
    palinex.rt.resolve_file_dialog(None).unwrap();
    palinex.settle();
    palinex.must_not_see("Saved to");
    palinex.must_not_see("Could not");

    // A folder that does not exist.
    let file = palinex.folder.join("missing/out.json");
    palinex.click("button", "Export JSON");
    palinex.rt.resolve_file_dialog(Some(file)).unwrap();
    palinex.wait_for("the error", |p| p.sees("Could not save the file: "));

    let file = palinex.folder.join("out.json");
    palinex
        .calls
        .fail("GET /api/benchmarks/", "The disk is full.");
    palinex.click("button", "Export JSON");
    palinex.rt.resolve_file_dialog(Some(file.clone())).unwrap();
    palinex.wait_for("the error", |p| p.sees("Export failed: The disk is full."));
    assert!(!file.exists());
}

#[test]
fn copy_json_copies_the_whole_set() {
    let mut palinex = with_seeded_set();
    palinex.click("button", "Copy JSON");
    palinex.must_see("Copied the task set as JSON.");
    let copied = palinex.rt.take_copy_request().unwrap();
    let set: Value = serde_json::from_str(&copied).unwrap();
    assert_eq!(set["benchmark"]["name"], "Python & JSON Core Evaluation");
    assert_eq!(set["tasks"].as_array().unwrap().len(), 3);
    assert_eq!(set["hidden_tests"].as_array().unwrap().len(), 3);
}

#[test]
fn edits_become_a_new_set_and_the_old_set_stays() {
    let mut palinex = with_set(&greeting("hello"));
    palinex.click("button", "Edit tasks");
    palinex.write("Task title", "Say hello politely");
    palinex.write(
        "Constraints (one per line)",
        "Return one word.\nUse no capitals.",
    );
    // Nothing is saved before the button.
    assert_eq!(palinex.calls.sent("POST").len(), 1);
    palinex.click("button", "Save as new benchmark");
    palinex.must_see("Saved edits as new benchmark #2 (1 tasks).");
    palinex.must_see("Say hello politely");
    assert!(!palinex.has("textbox", "Task title"));

    let sent = palinex.calls.sent("POST /api/benchmarks/import");
    let saved: Value = serde_json::from_str(sent[1]["content"].as_str().unwrap()).unwrap();
    let task = &saved["tasks"][0];
    assert_eq!(
        task["constraints"],
        json!(["Return one word.", "Use no capitals."])
    );
    assert_eq!(task["prompt"], greeting("hello")["tasks"][0]["prompt"]);
    // The answer that checks the task came along.
    let test = &saved["hidden_tests"][0];
    assert_eq!(test["reference_solution"], "hello");
    assert_eq!(test["verification_spec"]["expected"], "hello");

    let mut palinex = palinex.restart();
    palinex.go(Route::Compare(CompareTab::Sets));
    let sets = palinex.rt.find_all_by_role("button", "Greeting tests");
    assert_eq!(sets.len(), 2);
    let mut titles = Vec::new();
    for set in sets {
        palinex.rt.click(set.key.as_deref().unwrap());
        palinex.settle();
        titles.push(palinex.sees("Say hello politely"));
    }
    titles.sort();
    assert_eq!(titles, [false, true]);
}

#[test]
fn a_cancelled_edit_changes_nothing() {
    let mut palinex = with_set(&greeting("hello"));
    palinex.click("button", "Edit tasks");
    palinex.write("Task title", "Say goodbye");
    palinex.click("button", "Cancel edit");
    palinex.must_see("Say hello");
    palinex.must_not_see("Say goodbye");
    assert_eq!(palinex.calls.sent("POST").len(), 1);
}

#[test]
fn a_failed_save_keeps_the_edits() {
    let mut palinex = with_set(&greeting("hello"));
    palinex.click("button", "Edit tasks");
    palinex.write("Task title", "Say hello politely");
    palinex
        .calls
        .fail("POST /api/benchmarks/import", "The disk is full.");
    palinex.click("button", "Save as new benchmark");
    palinex.must_see("Save failed: The disk is full.");
    palinex.must_see("Say hello politely");
    palinex.calls.work_again();
    palinex.click("button", "Save as new benchmark");
    palinex.must_see("Saved edits as new benchmark #2 (1 tasks).");
}

#[test]
fn a_check_says_which_tasks_are_good() {
    let mut palinex = with_set(&greeting("hello"));
    palinex.click("button", "Check the tasks");
    palinex.must_see("Validation complete: 1 validated, 0 failed.");
    palinex.must_see("Validated");
    drop(palinex);

    let mut palinex = with_set(&greeting("goodbye"));
    palinex.click("button", "Check the tasks");
    palinex.must_see("Validation complete: 0 validated, 1 failed.");
    palinex.must_see("Failed validation");
    palinex.must_see("Validation errors");

    palinex
        .calls
        .fail("POST /api/benchmarks/", "The disk is full.");
    palinex.click("button", "Check the tasks");
    palinex.must_see("Validation failed: The disk is full.");
}

#[test]
fn a_check_runs_code_only_after_a_yes() {
    let mut set = greeting("def greet():\n    return 'hello'");
    set["hidden_tests"][0]["verification_type"] = json!("python_exec");
    set["hidden_tests"][0]["verification_spec"] = json!({
        "function": "greet",
        "tests": "import unittest\nfrom solution import greet\n",
    });
    let mut palinex = with_set(&set);
    // The test never starts Python.
    palinex.calls.answer(
        "POST /api/benchmarks/1/validate",
        200,
        json!({ "validated": 1, "failed_validation": 0 }),
    );
    let checks = "POST /api/benchmarks/1/validate";

    palinex.click("button", "Check the tasks");
    palinex.must_see(ASKS);
    assert!(palinex.calls.sent(checks).is_empty());
    palinex.click("button", "Cancel");
    palinex.must_not_see(ASKS);
    assert!(palinex.calls.sent(checks).is_empty());

    palinex.click("button", "Check the tasks");
    palinex.click("button", "Allow and run");
    palinex.must_not_see(ASKS);
    palinex.must_see("Validation complete: 1 validated, 0 failed.");
    let sent = palinex.calls.sent(checks);
    assert_eq!(sent, [json!({ "run_execution_check": true })]);
}
