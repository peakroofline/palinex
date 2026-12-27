//! "Task sets": the library, one set with its tasks, and the forms that make
//! a new one.

use px_ui::route::CompareTab;
use px_ui::theme::size;
use px_ui::widgets::{self, Look};
use px_ui::{App, Route, Screen, Theme, float, fmt};
use rune::{El, col, el, row, text};
use serde_json::Value;

use crate::data::*;
use crate::logic::{self, heading_text};
use crate::parts::{self, code, facts, message, note};
use crate::run::opens;
use crate::state::{
    self, Compare, DESCRIPTION, Job, List, SESSION, SIZES, SUITES, SetsState, TaskFields, of,
};

const FORMS: [(&str, &str); 5] = [
    ("Python coding tests", "Ready-made, no key needed to create"),
    ("Match my usage", "General tasks, mixed like your own work"),
    (
        "From a description",
        "Say what to test; Fireworks writes the tasks",
    ),
    ("From a past session", "Turn one agent session into a task"),
    ("Import a file", "JSON or JSONL"),
];

pub fn view(app: &App, state: &Compare, t: &Theme, tabs: Option<El>) -> Screen {
    let s = &state.sets;
    let mut layer = Vec::new();
    let (about, button) = match s.creating {
        Some(_) => (
            "Choose where the tasks come from.",
            widgets::button(
                t,
                "back to sets",
                "Back to task sets",
                Look::Plain,
                |app, _| of(app).sets.creating = None,
            ),
        ),
        None => (
            "A task set is a list of small tasks with an automatic check. Open one to read it.",
            widgets::button(
                t,
                "new task set",
                "New task set",
                if s.open.is_some() {
                    Look::Plain
                } else {
                    Look::Main
                },
                |app, _| {
                    let s = &mut of(app).sets;
                    s.creating = Some(0);
                    s.form.notice = None;
                },
            ),
        ),
    };
    let bar = row()
        .key("bar")
        .w_full()
        .center_y()
        .gap(12.0)
        .child(note(t, about).grow(1.0).w(0.0))
        .child(button);
    let body = match s.creating {
        Some(form) => create(app, state, t, form, &mut layer).key("create"),
        None => library(app, s, t).key("library"),
    };
    Screen {
        body: widgets::page(t, "compare sets", tabs.into_iter().chain([bar, body])),
        layer,
    }
}

fn library(app: &App, s: &SetsState, t: &Theme) -> El {
    let answer = app.query::<Vec<Bench>>("/api/benchmarks");
    let Some(all) = answer.data else {
        return match &answer.error {
            Some(error) => widgets::failed(t, error, "/api/benchmarks"),
            None => widgets::card_loading(t, 320.0),
        };
    };
    if all.is_empty() {
        return widgets::empty(
            t,
            "No task sets yet",
            "Choose New task set to make one, or run a test: the Python tests are added for you.",
            None,
        );
    }
    let shown: Vec<&Bench> = all
        .iter()
        .filter(|b| match s.filter {
            1 => b.has_executable_tasks,
            2 => b.origin == "synthetic",
            _ => true,
        })
        .collect();
    let rows = shown.iter().enumerate().map(|(i, b)| {
        rune::memo(
            b.id.to_string(),
            (&b.updated_at, b.task_count, s.open == Some(b.id), i, t.dark),
            || set_row(t, b, s.open == Some(b.id)),
        )
    });
    let list = col()
        .key("list")
        .grow(1.0)
        .flex_basis(300.0)
        .gap(7.0)
        .children(rows)
        .children(
            shown
                .is_empty()
                .then(|| note(t, "No task set of this kind.")),
        );
    let detail = el()
        .key("set")
        .grow(2.0)
        .flex_basis(480.0)
        .min_w(0.0)
        .child(match s.open {
            Some(id) => detail(app, s, t, id),
            None => widgets::empty(
                t,
                "No task set is open",
                "Choose a task set to read its tasks.",
                None,
            ),
        });
    col()
        .w_full()
        .gap(14.0)
        .child(row().child(widgets::segmented(
            t,
            "filter",
            &["All", "Runs real tests", "General"],
            s.filter,
            |app, i, _| of(app).sets.filter = i,
        )))
        .child(
            row()
                .w_full()
                .flex_wrap()
                .items_start()
                .gap(20.0)
                .child(list)
                .child(detail),
        )
}

fn set_row(t: &Theme, b: &Bench, open: bool) -> El {
    let id = b.id;
    let card = col()
        .w_full()
        .role("button")
        .label(heading_text(&b.name))
        .focusable(true)
        .gap(6.0)
        .px(14.0)
        .py(11.0)
        .radius(12.0)
        .hover(t.text.alpha(0.05))
        .on_press(move |app: &mut App, _: &mut rune::Tx| state::open_set(app, id))
        .child(
            row()
                .w_full()
                .items_start()
                .gap(10.0)
                .child(
                    widgets::strong(t, heading_text(&b.name))
                        .wrap()
                        .grow(1.0)
                        .w(0.0),
                )
                .child(widgets::muted(t, fmt::count(b.task_count, "task"))),
        )
        .child(note(t, logic::description(&b.description)).max_lines(2))
        .child(
            row()
                .w_full()
                .flex_wrap()
                .gap(6.0)
                .child(parts::tag(t, logic::origin_label(&b.origin)))
                .child(parts::tag(t, logic::capability(b, &[])))
                .children((!b.language.is_empty()).then(|| widgets::muted(t, &*b.language))),
        );
    if open {
        card.fill(t.accent_soft).border(1.0, t.accent)
    } else {
        card.fill(t.surface).border(1.0, t.border)
    }
}

fn detail(app: &App, s: &SetsState, t: &Theme, id: i64) -> El {
    let path = state::bench_path(id);
    let answer = app.query::<BenchDetail>(&path);
    let Some(d) = answer.data else {
        return match &answer.error {
            Some(error) => widgets::failed(t, error, path),
            None => widgets::card_loading(t, 420.0),
        };
    };
    let audits = app
        .query::<Vec<Audit>>(&format!("{path}/audits"))
        .data
        .unwrap_or_default();
    let b = &d.benchmark;
    let free = s.busy.is_none();
    let label = |job: Job, busy: &'static str, idle: &'static str| {
        if s.busy == Some(job) { busy } else { idle }
    };
    let tools = parts::disclosure(
        t,
        "more",
        "More",
        s.more,
        |app| {
            let s = &mut of(app).sets;
            s.more = !s.more;
        },
        || {
            row()
                .w_full()
                .flex_wrap()
                .gap(8.0)
                .child(parts::button_if(
                    t,
                    free,
                    "validate",
                    label(Job::Validate, "Validating…", "Check the tasks"),
                    Look::Plain,
                    move |app, _| state::validate_set(app, id),
                ))
                .child(parts::button_if(
                    t,
                    free,
                    "audit",
                    label(Job::Audit, "Auditing…", "Look for unclear tasks"),
                    Look::Plain,
                    move |app, _| state::audit_set(app, id),
                ))
                .child(widgets::button(
                    t,
                    "edit",
                    if s.edits.is_some() {
                        "Cancel edit"
                    } else {
                        "Edit tasks"
                    },
                    Look::Plain,
                    move |app, _| state::toggle_edit(app, id),
                ))
                .child(widgets::button(
                    t,
                    "export json",
                    "Export JSON",
                    Look::Plain,
                    move |app, tx| state::export_set(app, tx, id, false),
                ))
                .child(widgets::button(
                    t,
                    "export jsonl",
                    "Export JSONL",
                    Look::Plain,
                    move |app, tx| state::export_set(app, tx, id, true),
                ))
                .child(widgets::button(
                    t,
                    "copy json",
                    "Copy JSON",
                    Look::Plain,
                    move |app, _| state::copy_set(app, id),
                ))
        },
    );
    let language = if b.language.is_empty() {
        "language not set"
    } else {
        &*b.language
    };
    let mut out = widgets::card(t)
        .gap(14.0)
        .child(widgets::heading(t, heading_text(&b.name)).wrap())
        .child(facts(
            t,
            [
                parts::tag(t, logic::origin_label(&b.origin)),
                parts::tag(t, logic::capability(b, &d.hidden_tests)),
                widgets::muted(t, language.to_string()),
                widgets::muted(t, fmt::count(b.task_count, "task")),
                widgets::muted(t, format!("v{}", b.version)),
            ],
        ));
    let about = logic::description(&b.description);
    if !about.is_empty() {
        out = out.child(note(t, about));
    }
    out = out
        .child(row().w_full().child(widgets::button(
            t,
            "test with",
            "Run a test with it",
            Look::Main,
            move |app, _| state::test_with(app, id),
        )))
        .child(tools)
        .children(parts::notice(t, &s.notice));
    if s.edits.is_some() {
        out = out.child(note(t, "Edits are saved as a new benchmark version through the portable import format; hidden verifier specs are preserved."))
            .child(row().child(parts::button_if(t, free, "save edits", label(Job::Save, "Saving…", "Save as new benchmark"), Look::Plain, move |app, _| state::save_edits(app, id))));
    }
    if let Some(why) = logic::manifest(&d) {
        out = out.child(why_these(t, &why));
    }
    out.children(d.tasks.iter().map(|task| {
        let audit = audits.iter().find(|a| a.task_id == task.id);
        task_card(
            t,
            &d,
            task,
            audit,
            s.read == Some(task.id),
            s.edits.as_ref().and_then(|e| e.get(&task.id)),
        )
    }))
}

fn why_these(t: &Theme, m: &Value) -> El {
    let word = |name: &str| m.get(name).map(logic::text_of).unwrap_or_default();
    let refined = word("fingerprint_method") == "semantic_refined";
    let day = |name: &str| {
        m.get("period")
            .and_then(|p| p.get(name))
            .map(logic::text_of)
            .filter(|d| !d.is_empty())
    };
    let period = match (day("from"), day("to")) {
        (None, None) => "All recorded dates".into(),
        (from, to) => format!(
            "{} → {}",
            from.unwrap_or("…".into()),
            to.unwrap_or("…".into())
        ),
    };
    let or = |text: String, other: &str| {
        if text.is_empty() {
            other.to_string()
        } else {
            text
        }
    };
    let hash: String = word("fingerprint_hash").chars().take(12).collect();
    let mut meta = vec![
        format!("Period: {period}"),
        format!("Seed: {}", or(word("seed"), "—")),
        format!("Template v{}", or(word("template_version"), "1")),
    ];
    if !hash.is_empty() {
        meta.push(format!("hash {hash}"));
    }
    let wanted = logic::weights(m.get("requested_capability_weights"), |k, v| {
        format!("{k} {:.0}%", v * 100.0)
    })
    .unwrap_or("Suite type defaults".into());
    let made = logic::weights(m.get("realized_capability_counts"), |k, v| {
        format!("{k} ×{v}")
    })
    .unwrap_or("—".into());
    col()
        .key("why")
        .w_full()
        .gap(8.0)
        .padding(14.0)
        .radius(11.0)
        .fill(t.hover)
        .child(
            row()
                .center_y()
                .gap(9.0)
                .child(widgets::strong(t, "Why these tasks?"))
                .child(widgets::pill(
                    if refined {
                        "Semantic Refined"
                    } else {
                        "Deterministic"
                    },
                    if refined { t.good } else { t.muted },
                )),
        )
        .child(note(t, meta.join(" · ")))
        .child(note(t, format!("Requested weights: {wanted}")))
        .child(note(t, format!("Realized capability counts: {made}")))
        .children(logic::evidence(m).into_iter().map(|e| parts::bullet(t, e)))
}

fn task_card(
    t: &Theme,
    d: &BenchDetail,
    task: &Task,
    audit: Option<&Audit>,
    reading: bool,
    fields: Option<&TaskFields>,
) -> El {
    let id = task.id;
    let (status, color) = match &*task.validation_status {
        "validated" => ("Validated", t.good),
        "failed_validation" => ("Failed validation", t.bad),
        _ => ("Draft", t.muted),
    };
    let kind = [&*task.category, &*task.difficulty]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
        .replace('_', " ");
    let badge = audit.map(|a| {
        if a.leakage_risk == "high" || a.verdict == "fail" {
            widgets::pill("High Leakage", t.bad)
        } else if a.verdict == "needs_review" {
            widgets::pill("Needs Review", t.warn)
        } else {
            widgets::pill("Audit Pass", t.good)
        }
    });
    let mut out = col()
        .key(id.to_string())
        .w_full()
        .gap(8.0)
        .pt(14.0)
        .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
        .child(
            row()
                .w_full()
                .flex_wrap()
                .center_y()
                .gap(8.0)
                .children(fields.is_none().then(|| {
                    widgets::strong(t, heading_text(&task.title))
                        .wrap()
                        .shrink()
                        .key("title")
                }))
                .child(widgets::pill(status, color))
                .child(widgets::muted(t, kind))
                .children(badge),
        );
    let report = &task.validation_report_json.0;
    let hidden = logic::hidden(d, id);
    let spec = hidden.map(|h| &h.verification_spec_json.0);
    let said = |name: &str| {
        spec.and_then(|s| s.get(name))
            .map(logic::text_of)
            .unwrap_or_default()
    };
    if fields.is_none() {
        out = out
            .child(note(t, logic::plain_text(&task.prompt)).max_lines(2))
            .child(parts::disclosure(
                t,
                &format!("read {id}"),
                "Read the whole task",
                reading,
                move |app| {
                    let s = &mut of(app).sets;
                    s.read = (s.read != Some(id)).then_some(id);
                },
                || {
                    let mut meta = Vec::new();
                    if let Some(session) = task.source_session_id.as_ref().filter(|s| !s.is_empty())
                    {
                        meta.push(format!("session {session}"));
                    }
                    if let Some(h) = hidden {
                        meta.push(format!("verifier: {}", h.verification_type));
                    }
                    if !said("context_mode").is_empty() {
                        meta.push(format!("context: {}", said("context_mode")));
                    }
                    if let Some(why) = spec
                        .and_then(|s| s.get("why_generated"))
                        .filter(|w| w.is_object())
                    {
                        let word = |n: &str| why.get(n).map(logic::text_of).unwrap_or_default();
                        meta.push(format!(
                            "why: {} · {}",
                            word("capability"),
                            word("fingerprint_method")
                        ));
                    }
                    if let Some(passed) = report.get("passed").and_then(Value::as_bool) {
                        meta.push(
                            if passed {
                                "checks passed"
                            } else {
                                "checks failed"
                            }
                            .into(),
                        );
                    }
                    for (name, one) in
                        [("leakage_findings", "leakage finding"), ("errors", "error")]
                    {
                        let n = report
                            .get(name)
                            .and_then(Value::as_array)
                            .map_or(0, Vec::len);
                        if n > 0 {
                            meta.push(fmt::count(n as i64, one));
                        }
                    }
                    col()
                        .w_full()
                        .gap(8.0)
                        .child(code(t, &*task.prompt))
                        .child(note(t, meta.join(" · ")))
                },
            ));
    }
    let issues = if task.validation_status == "failed_validation" {
        logic::validation_issues(report)
    } else {
        Vec::new()
    };
    if !issues.is_empty() {
        out = out.child(
            col()
                .w_full()
                .gap(6.0)
                .padding(12.0)
                .radius(10.0)
                .fill(t.bad.alpha(0.08))
                .child(widgets::strong(t, "Validation errors"))
                .children(issues.into_iter().map(|i| parts::bullet(t, i))),
        );
    }
    if let Some(files) = spec
        .and_then(|s| s.get("target_files"))
        .and_then(Value::as_array)
        .filter(|f| !f.is_empty())
    {
        out = out.child(
            row()
                .w_full()
                .flex_wrap()
                .gap(6.0)
                .children(files.iter().map(|f| parts::tag(t, logic::text_of(f)))),
        );
    }
    if !said("verify_cmd").is_empty() {
        out = out.child(parts::mono(t, format!("verify_cmd: {}", said("verify_cmd"))).wrap());
    }
    let unverified = report
        .get("checks")
        .and_then(Value::as_array)
        .and_then(|c| {
            c.iter()
                .find(|c| {
                    c.get("name").and_then(Value::as_str) == Some("environment_execution_verified")
                })?
                .get("details")
                .map(logic::text_of)
        });
    if let Some(text) = unverified.filter(|u| !u.is_empty()) {
        out = out.child(message(t.warn, t, text));
    }
    out = out.children(audit.into_iter().flat_map(|a| &a.issues).map(|i| {
        let tip = if i.suggestion.is_empty() {
            String::new()
        } else {
            format!(" Suggestion: {}", i.suggestion)
        };
        parts::bullet(t, format!("[{}] {}: {}{tip}", i.severity, i.kind, i.detail))
    }));
    match fields {
        Some(f) => out.child(task_fields(t, id, f)),
        None => out,
    }
}

fn task_fields(t: &Theme, id: i64, f: &TaskFields) -> El {
    let line = |name: &'static str, edit, of_field: fn(&mut TaskFields) -> &mut rune::TextEdit| {
        parts::field(
            t,
            name,
            rune_kit::TextInput::new(edit)
                .label(name)
                .width(None)
                .on_edit(edit_of(id, of_field))
                .build(&t.kit),
            "",
        )
    };
    let area =
        |name: &'static str, rows, edit, of_field: fn(&mut TaskFields) -> &mut rune::TextEdit| {
            parts::field(
                t,
                name,
                rune_kit::TextArea::new(edit)
                    .label(name)
                    .rows(rows)
                    .width(None)
                    .on_edit(edit_of(id, of_field))
                    .build(&t.kit),
                "",
            )
            .w_full()
        };
    col()
        .w_full()
        .gap(10.0)
        .child(line("Task title", &f.title, |f| &mut f.title).w_full())
        .child(
            row()
                .w_full()
                .gap(10.0)
                .child(
                    line("Category", &f.category, |f| &mut f.category)
                        .grow(1.0)
                        .w(0.0),
                )
                .child(
                    line("Difficulty", &f.difficulty, |f| &mut f.difficulty)
                        .grow(1.0)
                        .w(0.0),
                ),
        )
        .child(area("Prompt", 4, &f.prompt, |f| &mut f.prompt))
        .child(area("Constraints (one per line)", 2, &f.constraints, |f| {
            &mut f.constraints
        }))
}

fn edit_of(
    id: i64,
    field: fn(&mut TaskFields) -> &mut rune::TextEdit,
) -> impl for<'a> Fn(&'a mut App) -> &'a mut rune::TextEdit + 'static {
    move |app| {
        field(
            of(app)
                .sets
                .edits
                .get_or_insert_default()
                .entry(id)
                .or_default(),
        )
    }
}

// ---- A new set ----

fn create(app: &App, state: &Compare, t: &Theme, form: usize, layer: &mut Vec<El>) -> El {
    let f = &state.sets.form;
    let busy = state.sets.busy == Some(Job::Create);
    let mut cards: Vec<El> = FORMS
        .iter()
        .enumerate()
        .map(|(i, (title, about))| {
            parts::pick_card(t, title, title, about, form == i, false, move |app, _| {
                let s = &mut of(app).sets;
                s.creating = Some(i);
                s.form.notice = None;
            })
        })
        .collect();
    cards.push(parts::pick_card(
        t,
        "past commit",
        "A past commit →",
        "The most realistic: your code and your tests",
        false,
        true,
        |app, _| app.go(Route::Compare(CompareTab::Replay)),
    ));
    let button = |ready: bool, now: &str, idle: &str| {
        row().child(parts::button_if(
            t,
            ready && !busy,
            "create set",
            if busy { now } else { idle },
            Look::Main,
            |app, _| state::create_set(app),
        ))
    };
    let has = |edit: &rune::TextEdit| !edit.text.trim().is_empty();
    let line = |name: &'static str, hint, edit, get| {
        parts::field(
            t,
            name,
            parts::input(t, name, hint, edit, get).build(&t.kit),
            "",
        )
        .grow(1.0)
        .flex_basis(220.0)
    };
    let grid = |fields: Vec<El>| {
        row()
            .w_full()
            .flex_wrap()
            .items_start()
            .gap(14.0)
            .children(fields)
    };
    let fields = match form {
        0 => vec![
            widgets::body(t, "Five small Python tasks: write a function, repair a bug, keep old behavior, transform data and write tests. Unit tests check every answer. Python 3 is required."),
            grid(vec![line("Name (optional)", "Python coding tests", &f.python_name, |c| &mut c.sets.form.python_name)]),
            button(true, "Creating…", "Create task set"),
        ],
        1 => vec![
            widgets::body(t, "General tasks, mixed to match the kinds of work in your history. They do not contain your own code."),
            row().w_full().flex_wrap().child(widgets::segmented(t, "suite", &SUITES.map(|s| s.1), f.suite, |app, i, _| of(app).sets.form.suite = i)),
            grid(vec![
                parts::field(t, "Tasks", widgets::segmented(t, "size", &SIZES.map(|n| n.to_string()).each_ref().map(|s| &**s), f.size, |app, i, _| of(app).sets.form.size = i), ""),
                line("Seed (optional)", "For repeatable tasks", &f.seed, |c| &mut c.sets.form.seed),
            ]),
            parts::check(t, "vary", "Let Fireworks vary the details", f.vary, |app| { let f = &mut of(app).sets.form; f.vary = !f.vary; }),
            button(true, "Generating…", "Create task set"),
        ],
        DESCRIPTION => {
            let status = app.query::<Semantic>("/api/semantic/status").data;
            let no_key = status.is_some_and(|s| !s.fireworks_configured || s.model.is_empty() || s.model == "unconfigured");
            let mut out = vec![
                grid(vec![
                    line("Benchmark name", "Optional name", &f.name, |c| &mut c.sets.form.name),
                    parts::field(t, "Task count", parts::number(t, "Task count", 1.0..=10.0, 1.0, &f.count, |c| &mut c.sets.form.count), "").grow(1.0).flex_basis(220.0),
                    line("Difficulty", "e.g. easy, medium, hard", &f.difficulty, |c| &mut c.sets.form.difficulty),
                    line("Language", "e.g. Rust, Python", &f.language, |c| &mut c.sets.form.language),
                    line("Category", "e.g. bug_fix_debug", &f.category, |c| &mut c.sets.form.category),
                ]),
                parts::field(t, "Description", parts::area("Description", "Describe the capability, bug class, or workflow the benchmark should test.", 5, &f.description, |c| &mut c.sets.form.description).build(&t.kit), "").w_full(),
                button(has(&f.description), "Generating…", "Generate benchmark"),
                note(t, "Natural-language generation calls the configured Fireworks model and stores validated task drafts."),
            ];
            if no_key { out.push(message(t.warn, t, "This needs a Fireworks key. Add one in Settings.")); }
            out
        }
        SESSION => {
            let sessions = app.query::<Vec<SessionRow>>("/api/sessions?limit=100");
            let first = (String::new(), "Pick a session".to_string());
            let options: Vec<_> = std::iter::once(first).chain(sessions.data.iter().flat_map(|s| s.iter()).map(|s| {
                let title = if s.title.is_empty() { &s.id } else { &s.title };
                (s.id.clone(), if s.project_name.is_empty() { title.clone() } else { format!("{title} · {}", s.project_name) })
            })).collect();
            let list = float::select(t, "session list", "Pick a session", &options, &f.session.text, state.list == Some(List::Session), opens(List::Session),
                |app, id, _| of(app).sets.form.session = rune::TextEdit::new(id), layer);
            vec![
                if sessions.first_load() { note(t, "Loading sessions…") } else { parts::field(t, "Session", list, "") },
                grid(vec![
                    line("Session id", "Pick a session or paste a session id", &f.session, |c| &mut c.sets.form.session),
                    line("Benchmark name", "Optional name", &f.session_name, |c| &mut c.sets.form.session_name),
                    line("Language", "Optional language", &f.session_language, |c| &mut c.sets.form.session_language),
                ]),
                button(has(&f.session), "Building…", "Create from session"),
                note(t, "Derives a redacted task draft from indexed session evidence. Works without Fireworks using the deterministic fallback."),
            ]
        }
        _ => vec![
            row().w_full().flex_wrap().items_end().gap(12.0)
                .child(parts::field(t, "Format", widgets::segmented(t, "format", &["Detect", "JSON", "JSONL"], f.format, |app, i, _| of(app).sets.form.format = i), ""))
                .child(widgets::button(t, "choose file", "Choose a file…", Look::Plain, |_, tx| state::choose_import_file(tx))),
            parts::field(t, "Benchmark JSON or JSONL", parts::area("Benchmark JSON or JSONL",
                r#"{"format":"palinex-benchmark-v1","benchmark":{"name":"…"},"tasks":[…],"hidden_tests":[…]}"#, 10, &f.text, |c| &mut c.sets.form.text).build(&t.kit), "").w_full(),
            button(has(&f.text), "Importing…", "Import benchmark"),
            note(t, "Imported tasks run through the deterministic validation gate on import."),
        ],
    };
    col()
        .w_full()
        .gap(16.0)
        .child(parts::pick_grid(cards))
        .children(parts::notice(t, &f.notice))
        .child(
            widgets::card(t)
                .key(FORMS[form.min(4)].0)
                .max_w(820.0)
                .gap(14.0)
                .transition(px_ui::motion::page())
                .child(text(FORMS[form.min(4)].0).font(size::HEADING).color(t.text))
                .children(fields),
        )
}
