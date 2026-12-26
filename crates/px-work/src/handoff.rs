//! A summary of a project for the next agent, and what Palinex remembers.

use std::rc::Rc;
use std::time::Duration;

use px_ui::theme::{digits, size};
use px_ui::widgets::{self, Look};
use px_ui::{App, Theme, fmt};
use rune::{Color, El, TextEdit, TextStyle, col, row, text};
use rune_kit::TextInput;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::project::page;
use crate::state::{Work, work};
use crate::words::problem;

const BUDGETS: [&str; 3] = ["compact", "standard", "detailed"];

pub struct Handoff {
    task: TextEdit,
    budget: usize,
    project: Option<i64>,
    run: u64,
    loading: bool,
    data: Option<Rc<Answer>>,
    error: Option<String>,
    copied: bool,
    /// "Copy Handoff" of the start page.
    pub copying: bool,
}

impl Default for Handoff {
    fn default() -> Self {
        Self {
            task: TextEdit::default(),
            budget: 1,
            project: None,
            run: 0,
            loading: false,
            data: None,
            error: None,
            copied: false,
            copying: false,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Answer {
    generated_at: String,
    stale_warnings: Vec<String>,
    stats: Stats,
    markdown: String,
    suggested_next_action: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Stats {
    estimated_tokens: i64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Memory {
    records: Vec<Record>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Record {
    id: i64,
    kind: String,
    confidence: Option<String>,
    display_content: String,
    freshness_state: String,
    evidence_count: i64,
    distinct_session_count: i64,
    user_confirmation_state: String,
}

fn place(id: i64) -> String {
    format!("/api/projects/{id}/context-handoff")
}

fn load(app: &mut App, id: i64) {
    let h = &mut work(app).handoff;
    if h.project != Some(id) {
        h.data = None;
        h.task = TextEdit::default();
    }
    h.project = Some(id);
    h.run += 1;
    h.loading = true;
    h.error = None;
    h.copied = false;
    let run = h.run;
    let mut body = json!({ "budget": BUDGETS[h.budget] });
    let task = h.task.text.trim();
    if !task.is_empty() {
        body["task"] = task.into();
    }
    app.api
        .post::<Answer>(place(id), &body, move |app, _, answer| {
            let h = &mut work(app).handoff;
            // A newer request answers this question.
            if h.run != run {
                return;
            }
            h.loading = false;
            match answer {
                Ok(a) => h.data = Some(Rc::new(a)),
                Err(e) => {
                    h.data = None;
                    h.error = Some(format!("Could not generate handoff: {}", e.message));
                }
            }
        });
}

/// Make a handoff and copy it at once.
pub fn copy_new(app: &mut App, id: i64) {
    if std::mem::replace(&mut work(app).handoff.copying, true) {
        return;
    }
    app.api.post::<Answer>(
        place(id),
        &json!({ "budget": "standard" }),
        |app, tx, answer| {
            work(app).handoff.copying = false;
            match answer {
                Ok(a) => {
                    tx.copy(a.markdown);
                    app.toast("Handoff copied to clipboard.", false, tx)
                }
                Err(e) => app.toast(
                    format!("Could not generate handoff: {}", e.message),
                    true,
                    tx,
                ),
            }
        },
    );
}

pub fn view(app: &App, t: &Theme, w: &Work, id: i64) -> El {
    let h = &w.handoff;
    if h.project != Some(id) {
        app.api.mailbox.send(move |app, _| {
            if work(app).handoff.project != Some(id) {
                load(app, id)
            }
        });
    }
    let own = h.project == Some(id);
    let data = h.data.as_ref().filter(|_| own);
    let task = TextInput::new(&h.task)
        .placeholder("What should the next agent do? Leave empty for a general handoff.")
        .label("Task focus (optional)")
        .width(None)
        .on_edit(|app: &mut App| &mut work(app).handoff.task)
        .on_submit(move |app: &mut App, _| load(app, id))
        .build(&t.kit);
    let mut bar = row()
        .key("bar")
        .w_full()
        .flex_wrap()
        .center_y()
        .gap(10.0)
        .child(widgets::muted(t, "Length"))
        .child(widgets::segmented(
            t,
            "budget",
            &["Compact", "Standard", "Detailed"],
            h.budget,
            move |app, n, _| {
                work(app).handoff.budget = n;
                load(app, id)
            },
        ));
    if let Some(a) = data {
        bar = bar.child(
            text(format!(
                "~{} tokens",
                fmt::number(a.stats.estimated_tokens as f64)
            ))
            .font(digits(size::SMALL))
            .color(t.muted),
        );
    }
    let busy = h.loading || !own;
    let words = data.cloned();
    let can_copy = data.is_some_and(|a| !a.markdown.is_empty()) && !busy;
    bar = bar
        .child(rune::el().grow(1.0))
        .child(
            widgets::button(
                t,
                "again",
                if busy { "Generating…" } else { "Regenerate" },
                Look::Plain,
                move |app, _| load(app, id),
            )
            .disabled(busy),
        )
        .child(
            widgets::button(
                t,
                "copy",
                if h.copied { "Copied!" } else { "Copy handoff" },
                Look::Main,
                move |app, tx| {
                    let Some(a) = &words else { return };
                    tx.copy(a.markdown.clone());
                    let h = &mut work(app).handoff;
                    h.copied = true;
                    let run = h.run;
                    app.api.later(Duration::from_secs(2), move |app, _| {
                        let h = &mut work(app).handoff;
                        if h.run == run {
                            h.copied = false;
                        }
                    });
                },
            )
            .disabled(!can_copy)
            .opacity(if can_copy { 1.0 } else { 0.5 }),
        );
    let mut parts = vec![
        col()
            .key("task")
            .w_full()
            .gap(6.0)
            .child(widgets::muted(t, "Next task"))
            .child(task),
        bar,
    ];
    if let Some(e) = h.error.as_ref().filter(|_| own) {
        parts.push(problem(t, "retry handoff", e, move |app, _| load(app, id)));
    }
    match data {
        Some(a) => {
            if !a.stale_warnings.is_empty() {
                parts.push(
                    row()
                        .key("stale")
                        .w_full()
                        .gap(8.0)
                        .child(widgets::pill("stale files", t.warn))
                        .child(
                            widgets::body(t, a.stale_warnings.join(" · "))
                                .grow(1.0)
                                .w(0.0),
                        ),
                );
            }
            let mut head = row().w_full().gap(12.0).child(widgets::muted(
                t,
                format!("Generated {}", fmt::ago(&a.generated_at)),
            ));
            if let Some(next) = a.suggested_next_action.as_ref().filter(|s| !s.is_empty()) {
                head = head.child(
                    widgets::muted(t, format!("Next: {next}"))
                        .grow(1.0)
                        .w(0.0)
                        .truncate()
                        .help(next.clone()),
                );
            }
            parts.push(
                widgets::card(t)
                    .key("text")
                    .opacity(if h.loading { 0.55 } else { 1.0 })
                    .child(head)
                    .child(
                        text(a.markdown.clone())
                            .font(TextStyle::new(12.5, 450.0).lh(19.5).mono())
                            .color(t.text)
                            .wrap_anywhere()
                            .selectable(true)
                            .w_full(),
                    ),
            );
        }
        None if h.error.is_none() || !own => {
            parts.push(widgets::card_loading(t, 360.0).key("loading"))
        }
        None => {}
    }
    parts.push(memory(app, t, id).key("memory"));
    page(t, "handoff", parts)
}

fn freshness(t: &Theme, state: &str) -> Color {
    match state {
        "confirmed" => t.good,
        "rejected" | "superseded" => t.bad,
        "stale" | "uncertain" => t.warn,
        _ => t.text_2,
    }
}

fn confirm(app: &mut App, id: i64, record: i64, state: &'static str) {
    let path = format!("/api/projects/{id}/memory");
    app.api.post::<Value>(
        format!("{path}/{record}/confirm"),
        &json!({ "state": state }),
        move |app, tx, answer| match answer {
            Ok(_) => {
                app.api.refresh(&path);
                app.toast(format!("Project memory {state}."), false, tx)
            }
            Err(e) => app.toast(
                format!("Could not update project memory: {}", e.message),
                true,
                tx,
            ),
        },
    );
}

fn memory(app: &App, t: &Theme, id: i64) -> El {
    let path = format!("/api/projects/{id}/memory");
    let answer = app.query::<Memory>(&path);
    let count = answer
        .data
        .as_ref()
        .map(|m| widgets::muted(t, fmt::count(m.records.len() as i64, "record")));
    let c = widgets::section(t, "What Palinex remembers about this project", count);
    match (&answer.data, &answer.error) {
        (None, Some(e)) => c.child(widgets::failed(t, e, path)),
        (None, None) => c.child(widgets::skeleton(t, 340.0, 13.0)).child(widgets::skeleton(t, 280.0, 13.0)),
        (Some(m), _) if m.records.is_empty() => c.child(widgets::muted(t, "No durable project memory recorded yet. It builds from confirmed commands, constraints, and resolutions.").wrap()),
        (Some(m), _) => c.children(m.records.iter().take(8).map(|r| {
            let state = r.user_confirmation_state.as_str();
            let act = |key: &str, on: bool, words: [&'static str; 2], to: &'static str| {
                let record = r.id;
                widgets::button(t, &format!("{key} {record}"), words[usize::from(on)], Look::Quiet, move |app, _| confirm(app, id, record, to)).disabled(on).opacity(if on { 0.6 } else { 1.0 })
            };
            let facts = format!("{} · confidence: {} · {} · {}", r.kind.replace('_', " "), r.confidence.as_deref().unwrap_or("low"), fmt::count(r.evidence_count, "observation"), fmt::count(r.distinct_session_count, "session"));
            row().w_full().gap(12.0).center_y().pt(10.0).border_sides([1.0, 0.0, 0.0, 0.0], t.border)
                .child(col().grow(1.0).w(0.0).gap(5.0).child(widgets::body(t, r.display_content.clone()).color(t.text).wrap_anywhere().selectable(true))
                    .child(row().w_full().gap(8.0).center_y().child(widgets::pill(r.freshness_state.clone(), freshness(t, &r.freshness_state))).child(widgets::muted(t, facts).truncate().grow(1.0).w(0.0))))
                .child(act("confirm", state == "confirmed", ["Confirm", "Confirmed"], "confirmed")).child(act("reject", state == "rejected", ["Reject", "Rejected"], "rejected"))
        })),
    }
}
