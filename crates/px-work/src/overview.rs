//! What Palinex learned from the history of one project.

use px_ui::api::Query;
use px_ui::widgets::{self, Look};
use px_ui::{App, Route, Theme, fmt};
use rune::{El, col, row, text};
use serde::Deserialize;

use crate::project::page;
use crate::state::{Work, work};
use crate::words::{MONO, link, objective, short_command, table};

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Intelligence {
    pub name: String,
    pub path: Option<String>,
    pub last_active_at: Option<String>,
    pub session_count: i64,
    pub active_sources: Vec<String>,
    pub active_models: Vec<String>,
    pub last_objective: Option<String>,
    pub last_session_id: Option<String>,
    verified_commands: Vec<Command>,
    central_files: Vec<File>,
    known_blockers: Vec<Blocker>,
    unresolved_work: Vec<String>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Command {
    command: String,
    success_count: i64,
    failure_count: i64,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct File {
    path: String,
    read_count: i64,
    edit_count: i64,
    session_count: i64,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Blocker {
    signature: String,
    sample: String,
    occurrences: i64,
    session_count: i64,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Abandoned {
    session_id: String,
    last_active_at: Option<String>,
    objective: Option<String>,
}

pub fn path(id: i64) -> String {
    format!("/api/projects/{id}/intelligence")
}

pub fn active(at: Option<&str>) -> String {
    format!(
        "Last active {}",
        at.map(fmt::ago)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".into())
    )
}

/// How many items show, and the button that shows the others.
fn some(t: &Theme, w: &Work, name: &'static str, total: usize, few: usize) -> (usize, Option<El>) {
    if total <= few {
        return (total, None);
    }
    let open = w.open.contains(name);
    let label = if open {
        "Show fewer".to_string()
    } else {
        format!("Show all {total}")
    };
    let more = row().child(widgets::button(
        t,
        name,
        &label,
        Look::Quiet,
        move |app, _| {
            let w = work(app);
            if !w.open.remove(name) {
                w.open.insert(name);
            }
        },
    ));
    (if open { total } else { few }, Some(more))
}

fn add(c: El, more: Option<El>) -> El {
    match more {
        Some(m) => c.child(m),
        None => c,
    }
}

pub fn view(app: &App, t: &Theme, w: &Work, id: i64, intel: &Query<Intelligence>) -> El {
    let Some(i) = intel.data.as_deref() else {
        return page(
            t,
            "overview",
            match &intel.error {
                Some(e) => vec![widgets::failed(t, e, path(id)).key("failed")],
                None => [92.0, 170.0, 240.0]
                    .map(|h| widgets::card_loading(t, h).key(format!("loading {h}")))
                    .into(),
            },
        );
    };
    let last = i.last_session_id.clone().map(|id| {
        widgets::button(
            t,
            "last",
            "Open the last session",
            Look::Plain,
            move |app, _| app.go(Route::Session(id.clone())),
        )
    });
    let stopped = widgets::section(t, "Where you stopped", last).child(
        widgets::body(
            t,
            objective(i.last_objective.as_deref()).unwrap_or_else(|| {
                "The last request was not recorded. Open the last session to see it.".into()
            }),
        )
        .selectable(true),
    );

    let n = |v: i64| fmt::number(v as f64);
    let (count, more) = some(t, w, "commands", i.verified_commands.len(), 6);
    let commands = widgets::section(t, "Commands that work", None);
    let commands = if count == 0 {
        commands.child(widgets::muted(t, "No verified commands observed yet."))
    } else {
        add(
            commands.child(table(
                t,
                &["Command", "Passed", "Failed"],
                i.verified_commands[..count].iter().map(|c| {
                    (
                        short_command(&c.command),
                        c.command.clone(),
                        vec![n(c.success_count), n(c.failure_count)],
                    )
                }),
            )),
            more,
        )
    };
    let (count, more) = some(t, w, "files", i.central_files.len(), 6);
    let files = widgets::section(t, "Most used files", None);
    let files = if count == 0 {
        files.child(widgets::muted(t, "No central files observed yet."))
    } else {
        add(
            files.child(table(
                t,
                &["File", "Reads", "Edits", "Sessions"],
                i.central_files[..count].iter().map(|f| {
                    (
                        f.path.clone(),
                        f.path.clone(),
                        vec![n(f.read_count), n(f.edit_count), n(f.session_count)],
                    )
                }),
            )),
            more,
        )
    };

    let item = |c: El| {
        col()
            .w_full()
            .gap(5.0)
            .pt(10.0)
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
            .child(c)
    };
    let mut wrong = widgets::section(t, "What went wrong before", None);
    if i.known_blockers.is_empty() && i.unresolved_work.is_empty() {
        wrong = wrong.child(widgets::muted(t, "No recurring blockers observed."));
    }
    let (count, more) = some(t, w, "blockers", i.known_blockers.len(), 4);
    wrong = add(
        wrong.children(i.known_blockers[..count].iter().map(|b| {
            item(
                text(b.signature.clone())
                    .font(MONO)
                    .color(t.text)
                    .wrap_anywhere(),
            )
            .child(widgets::muted(
                t,
                format!(
                    "{} in {}",
                    fmt::count(b.occurrences, "time"),
                    fmt::count(b.session_count, "session")
                ),
            ))
            .child(
                widgets::body(t, b.sample.clone())
                    .wrap_anywhere()
                    .max_lines(3)
                    .help(b.sample.clone()),
            )
        })),
        more,
    );
    if !i.unresolved_work.is_empty() {
        let (count, more) = some(t, w, "unresolved", i.unresolved_work.len(), 3);
        wrong = add(
            wrong.child(widgets::strong(t, "Unresolved work")).children(
                i.unresolved_work[..count]
                    .iter()
                    .map(|s| item(widgets::body(t, s.clone()).wrap_anywhere())),
            ),
            more,
        );
    }

    let place = format!("/api/abandoned-work?project_id={id}");
    let left = app.query::<Vec<Abandoned>>(&place);
    let mut open = widgets::section(t, "Work you did not finish", None);
    open = match (&left.data, &left.error) {
        (None, Some(e)) => open.child(widgets::failed(t, e, place)),
        (None, None) => open
            .child(widgets::skeleton(t, 260.0, 13.0).key("loading 1"))
            .child(widgets::skeleton(t, 180.0, 11.0).key("loading 2")),
        (Some(all), _) if all.is_empty() => open.child(widgets::muted(
            t,
            "No abandoned work detected for this project.",
        )),
        (Some(all), _) => {
            let (count, more) = some(t, w, "abandoned", all.len(), 4);
            add(
                open.children(all[..count].iter().enumerate().map(|(n, a)| {
                    let id = a.session_id.clone();
                    item(
                        widgets::strong(
                            t,
                            objective(a.objective.as_deref())
                                .unwrap_or_else(|| "Unfinished session".into()),
                        )
                        .wrap()
                        .max_lines(3),
                    )
                    .child(widgets::muted(t, active(a.last_active_at.as_deref())))
                    .child(link(
                        t,
                        &format!("open {n}"),
                        "Open session →",
                        move |app, _| app.go(Route::Session(id.clone())),
                    ))
                })),
                more,
            )
        }
    };
    let pair = |a: El, b: El| {
        row()
            .w_full()
            .flex_wrap()
            .items_start()
            .gap(16.0)
            .child(a.grow(1.0).w(0.0).min_w(320.0))
            .child(b.grow(1.0).w(0.0).min_w(320.0))
    };
    page(
        t,
        "overview",
        [
            stopped.key("stopped"),
            pair(commands, files).key("commands and files"),
            pair(wrong, open).key("problems"),
        ],
    )
}
