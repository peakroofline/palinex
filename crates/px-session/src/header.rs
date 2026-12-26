//! What a session is: title, facts, linked sessions and what to do with it.

use px_ui::route::{CompareTab, NewTask, ReplayProject, WorkTab};
use px_ui::theme::size;
use px_ui::widgets::{self, Look};
use px_ui::{App, Route, Theme, fmt, models};
use rune::{El, TextStyle, col, el, row, text};
use serde::Deserialize;

use crate::Status;
use crate::events::{Session, heading};
use crate::raven;
use crate::state::{Transcript, get_mut};
use crate::transcript::text_link;

#[derive(Deserialize)]
struct Project {
    id: i64,
    name: String,
    root_path: Option<String>,
}

/// Sessions of one thread have one title, so the agent tells them apart.
fn linked_title(status: &Status, source: &str, title: &str, kind: Option<&str>) -> String {
    if kind == Some("thread") {
        format!("{} · {}", status.label(source), heading(title))
    } else {
        heading(title)
    }
}

/// The API gives the name of the project. Two projects can have one name, so
/// the folder decides first.
fn project_of(projects: &[Project], session: &Session, cwd: Option<&str>) -> Option<i64> {
    if session.project_id.is_some() {
        return session.project_id;
    }
    let name = session.project_name.as_deref()?;
    let named = || projects.iter().filter(|p| p.name == name);
    named()
        .find(|p| p.root_path.is_some() && p.root_path.as_deref() == cwd)
        .or_else(|| named().next())
        .map(|p| p.id)
}

pub fn view(app: &App, t: &Theme, s: &Transcript) -> El {
    let (f, session) = (&s.facts, &s.facts.session);
    let status = app.query::<Status>("/api/status").data.unwrap_or_default();
    let projects = app.query::<Vec<Project>>("/api/projects").data;
    let project = projects.and_then(|p| project_of(&p, session, f.cwd.as_deref()));
    let fact = |words: String| text(words).font(size::SMALL).color(t.muted);
    let dot = || text("·").font(size::SMALL).color(t.muted);
    let mut meta = row()
        .w_full()
        .flex_wrap()
        .center_y()
        .gap(6.0)
        .child(
            row()
                .center_y()
                .gap(6.0)
                .child(el().size(8.0, 8.0).radius(4.0).fill(models::color(
                    t.dark,
                    session.primary_model.as_deref().unwrap_or(""),
                )))
                .child(fact(
                    session
                        .primary_model
                        .clone()
                        .unwrap_or_else(|| "unknown model".into()),
                )),
        )
        .child(dot());
    let name = session
        .project_name
        .clone()
        .unwrap_or_else(|| "No project".into());
    meta = meta
        .child(match project {
            Some(id) => text_link(t, "project", name, move |app, _| app.go(Route::project(id))),
            None => fact(name),
        })
        .child(dot());
    let took = f.duration();
    let date = fmt::or_dash(session.started_at.as_deref(), fmt::full_date);
    meta = meta
        .child(fact(if took.is_empty() {
            date
        } else {
            format!("{date}, {took}")
        }))
        .child(dot())
        .child(fact(f.tokens()))
        .child(dot())
        .child(fact(session.cost()).help(session.cost_help()));
    let git = f.git();
    if !git.is_empty() {
        meta = meta.child(dot()).child(fact(git).help(f.git_help()));
    }

    let mut c = col()
        .w_full()
        .px(22.0)
        .pt(70.0)
        .pb(10.0)
        .gap(7.0)
        .child(
            text(session.heading())
                .font(TextStyle::new(17.0, 640.0))
                .color(t.text)
                .wrap()
                .selectable(true),
        )
        .child(meta);
    if let Some(parent) = &f.parent {
        let id = parent.id.clone();
        let kind = session.parent_kind.as_deref();
        c = c.child(
            row()
                .w_full()
                .gap(6.0)
                .child(fact(
                    if kind == Some("subagent") {
                        "Subagent of"
                    } else {
                        "Continued from"
                    }
                    .into(),
                ))
                .child(text_link(
                    t,
                    "parent",
                    linked_title(
                        &status,
                        &parent.source_name,
                        parent.title.as_deref().unwrap_or(&parent.id),
                        kind,
                    ),
                    move |app, _| app.go(Route::Session(id.clone())),
                )),
        );
    }
    if !f.children.is_empty() {
        let id = s.id.clone();
        c = c.child(row().child(text_link(
            t,
            "children",
            format!(
                "{} {}",
                if s.children_open { "Hide" } else { "Show" },
                session.children_label()
            ),
            move |app, _| {
                if let Some(s) = get_mut(app, &id) {
                    s.children_open = !s.children_open;
                }
            },
        )));
        if s.children_open {
            c = c.child(
                col()
                    .w_full()
                    .pl(12.0)
                    .gap(5.0)
                    .children(f.children.iter().map(|child| {
                        let id = child.id.clone();
                        let title = linked_title(
                            &status,
                            &child.source_name,
                            child.title.as_deref().unwrap_or(&child.id),
                            child.parent_kind.as_deref(),
                        );
                        row().w_full().child(text_link(
                            t,
                            &child.id,
                            format!("{title} · {}", child.cost()),
                            move |app, _| app.go(Route::Session(id.clone())),
                        ))
                    })),
            );
        }
    }
    let cwd = f
        .cwd
        .clone()
        .unwrap_or_else(|| "No working directory recorded".into());
    c = c.child(
        text(cwd)
            .font(TextStyle::new(12.0, 450.0).mono())
            .color(t.muted)
            .truncate()
            .selectable(true),
    );

    let configured = status.openrouter_configured;
    let answer = raven::evaluation(app, &s.id);
    let label = if s.raven.busy {
        "Evaluating…"
    } else if answer.is_some() {
        "Re-evaluate"
    } else {
        "Evaluate with raven-1"
    };
    let (audit, task) = (s.id.clone(), s.id.clone());
    let help = if configured {
        "Run raven-1 trajectory evaluation on a redacted trace"
    } else {
        "Configure OpenRouter in Settings to evaluate with raven-1"
    };
    let mut acts = row()
        .w_full()
        .flex_wrap()
        .center_y()
        .gap(8.0)
        .pt(4.0)
        .child(
            widgets::button(t, "raven", label, Look::Plain, move |app, _| {
                raven::evaluate(app, &audit, configured, false)
            })
            .disabled(s.raven.busy)
            .help(help),
        );
    if !configured {
        acts = acts.child(text_link(
            t,
            "openrouter",
            "Configure OpenRouter".into(),
            |app, _| app.go(Route::Settings),
        ));
    }
    if let Some(id) = project {
        acts = acts.child(widgets::button(
            t,
            "context",
            "Generate context",
            Look::Plain,
            move |app, _| {
                app.go(Route::Work {
                    project: Some(id),
                    tab: WorkTab::Context,
                })
            },
        ));
    }
    acts = acts.child(
        widgets::button(t, "task", "Make a task", Look::Plain, move |app, _| {
            app.slot_mut::<NewTask>().0 = Some(task.clone());
            app.go(Route::Compare(CompareTab::Sets));
        })
        .help("Test this as a benchmark"),
    );
    if let Some(id) = project {
        acts = acts.child(widgets::button(
            t,
            "environment",
            "Inspect environment",
            Look::Plain,
            move |app, _| {
                app.slot_mut::<ReplayProject>().0 = Some(id);
                app.go(Route::Compare(CompareTab::Replay));
            },
        ));
    }
    c = c.child(acts);
    if let Some(panel) = raven::view(t, s, configured, answer.as_deref()) {
        c = c.child(el().h(4.0)).child(panel);
    }
    c.child(el().h(4.0)).child(widgets::divider(t))
}
