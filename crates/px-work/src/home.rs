//! What shows before a project is picked: the project to go on with.

use px_ui::route::WorkTab;
use px_ui::theme::size;
use px_ui::widgets::{self, Look};
use px_ui::{App, Route, Theme, fmt};
use rune::{El, col, row, text};

use crate::handoff;
use crate::overview::{self, Intelligence};
use crate::state::{self, Project, Work};
use crate::words::{MONO, heading, objective};

pub fn view(app: &App, t: &Theme, w: &Work) -> El {
    let answer = app.query::<Vec<Project>>("/api/projects");
    let mut parts = Vec::new();
    match (&answer.data, &answer.error) {
        (None, Some(e)) => parts.push(widgets::failed(t, e, "/api/projects")),
        (None, None) => parts.push(widgets::card_loading(t, 218.0)),
        (Some(all), _) => match all
            .iter()
            .max_by(|a, b| a.last_active.cmp(&b.last_active).then(b.name.cmp(&a.name)))
        {
            Some(p) => parts.push(go_on(app, t, w, p)),
            None => parts.push(widgets::empty(
                t,
                "No projects indexed yet.",
                "Rescan local data to get started.",
                None,
            )),
        },
    }
    parts.push(col().w_full().gap(8.0).child(widgets::heading(t, "One place for projects and sessions"))
        .child(widgets::body(t, "Pick a project on the left to see its overview, handoff and context files. Type in the search to find projects, sessions, messages and known fixes across everything.").max_w(620.0)));
    widgets::page(t, "work home", parts).w(0.0).h_full()
}

fn go_on(app: &App, t: &Theme, w: &Work, p: &Project) -> El {
    let id = p.id;
    let path = overview::path(id);
    let intel = app.query::<Intelligence>(&path);
    let mut c = widgets::section(
        t,
        "Good to continue",
        Some(widgets::muted(t, "Most recent project")),
    )
    .child(
        col()
            .w_full()
            .gap(4.0)
            .child(text(heading(&p.name)).font(size::TITLE).color(t.text))
            .child(
                text(p.root_path.clone().unwrap_or_default())
                    .font(MONO)
                    .color(t.muted)
                    .truncate(),
            ),
    );
    match (&intel.data, &intel.error) {
        (Some(i), _) => {
            let status = state::status(app);
            let agents = i
                .active_sources
                .iter()
                .take(2)
                .map(|s| status.label(s))
                .collect::<Vec<_>>()
                .join(", ");
            let agents = if agents.is_empty() {
                "no sources".into()
            } else {
                agents
            };
            c = c.child(widgets::body(
                t,
                format!(
                    "{} · {} · {agents}",
                    fmt::count(i.session_count, "session"),
                    overview::active(i.last_active_at.as_deref())
                ),
            ));
            c = c.child(match objective(i.last_objective.as_deref()) {
                Some(last) => col()
                    .w_full()
                    .gap(3.0)
                    .child(widgets::muted(t, "Last objective"))
                    .child(widgets::body(t, last).color(t.text)),
                None => widgets::muted(t, "No last objective recorded for this project yet."),
            });
        }
        (None, Some(e)) => c = c.child(widgets::failed(t, e, path)),
        _ => {
            c = c
                .child(widgets::skeleton(t, 300.0, 13.0))
                .child(widgets::skeleton(t, 240.0, 13.0))
        }
    }
    let busy = w.handoff.copying;
    let mut acts = row()
        .w_full()
        .flex_wrap()
        .gap(8.0)
        .pt(4.0)
        .child(
            widgets::button(
                t,
                "copy",
                if busy {
                    "Preparing handoff…"
                } else {
                    "Copy Handoff"
                },
                Look::Main,
                move |app, _| handoff::copy_new(app, id),
            )
            .disabled(busy),
        )
        .child(widgets::button(
            t,
            "handoff",
            "Open Handoff",
            Look::Plain,
            move |app, _| {
                app.go(Route::Work {
                    project: Some(id),
                    tab: WorkTab::Handoff,
                })
            },
        ))
        .child(widgets::button(
            t,
            "details",
            "Project Details",
            Look::Plain,
            move |app, _| app.go(Route::project(id)),
        ));
    if let Some(last) = intel.data.as_ref().and_then(|i| i.last_session_id.clone()) {
        acts = acts.child(widgets::button(
            t,
            "last",
            "Open Last Session",
            Look::Plain,
            move |app, _| app.go(Route::Session(last.clone())),
        ));
    }
    c.child(acts)
}
