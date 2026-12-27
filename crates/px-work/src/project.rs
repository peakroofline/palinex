//! One project: its name, its tabs and the dialog that removes it.

use std::rc::Rc;

use px_ui::route::WorkTab;
use px_ui::widgets::{self, Look};
use px_ui::{App, Route, Theme, float, fmt};
use rune::{El, col, row, text};

use crate::overview::{self, Intelligence};
use crate::state::{self, Project, Remove, Work, work};
use crate::words::{MONO, heading, link};
use crate::{context, handoff, sessions};

const TABS: [(WorkTab, &str); 4] = [
    (WorkTab::Overview, "Overview"),
    (WorkTab::Handoff, "Handoff"),
    (WorkTab::Context, "Context files"),
    (WorkTab::Sessions, "Sessions"),
];

pub fn view(app: &App, t: &Rc<Theme>, w: &Work, id: i64, tab: WorkTab, layer: &mut Vec<El>) -> El {
    let known = app
        .query::<Vec<Project>>("/api/projects")
        .data
        .and_then(|all| all.iter().find(|p| p.id == id).cloned());
    let intel = app.query::<Intelligence>(&overview::path(id));
    let i = intel.data.as_deref();
    let name = heading(
        i.map(|i| i.name.as_str())
            .filter(|n| !n.is_empty())
            .or(known.as_ref().map(|p| p.name.as_str()))
            .unwrap_or(&format!("Project #{id}")),
    );
    let folder = i
        .and_then(|i| i.path.clone())
        .or_else(|| known.as_ref().and_then(|p| p.root_path.clone()))
        .unwrap_or_default();
    let count = i
        .map(|i| i.session_count)
        .or(known.as_ref().map(|p| p.sessions))
        .unwrap_or(0);
    let mut facts = vec![
        fmt::count(count, "session"),
        overview::active(
            i.and_then(|i| i.last_active_at.as_deref())
                .or(known.as_ref().and_then(|p| p.last_active.as_deref())),
        ),
    ];
    let mut models = String::new();
    if let Some(i) = i {
        let status = state::status(app);
        if !i.active_sources.is_empty() {
            facts.push(
                i.active_sources
                    .iter()
                    .map(|s| status.label(s))
                    .collect::<Vec<_>>()
                    .join(", "),
            );
        }
        if !i.active_models.is_empty() {
            facts.push(fmt::count(i.active_models.len() as i64, "model"));
            models = i.active_models.join(", ");
        }
    }
    let go = move |tab| Route::Work {
        project: Some(id),
        tab,
    };
    let target = Project {
        id,
        name: name.clone(),
        root_path: Some(folder.clone()),
        ..Project::default()
    };
    let labels = TABS.map(|(_, label)| label);
    let picked = TABS.iter().position(|(x, _)| *x == tab).unwrap_or(0);
    let mut acts = row().w_full().flex_wrap().gap(8.0).pt(2.0);
    // The Handoff tab has its own main button.
    if tab != WorkTab::Handoff {
        acts = acts.child(widgets::button(
            t,
            "continue",
            "Continue in another agent",
            if tab == WorkTab::Context {
                Look::Plain
            } else {
                Look::Main
            },
            move |app, _| app.go(go(WorkTab::Handoff)),
        ));
    }
    acts = acts.child(widgets::button(
        t,
        "remove",
        "Remove from index",
        Look::Plain,
        move |app, _| {
            work(app).remove = Some(Remove {
                project: target.clone(),
                busy: false,
                error: None,
            })
        },
    ));
    let head = col()
        .w_full()
        .px(28.0)
        .pt(62.0)
        .pb(12.0)
        .gap(6.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(link(t, "back", "← Work", |app, _| {
            app.go(Route::Work {
                project: None,
                tab: WorkTab::Overview,
            })
        }))
        .child(widgets::title(t, name))
        .child(
            text(folder)
                .font(MONO)
                .color(t.muted)
                .truncate()
                .selectable(true),
        )
        .child(widgets::muted(t, facts.join(" · ")).wrap().help(models))
        .child(acts)
        .child(row().pt(4.0).child(widgets::segmented(
            t,
            "tabs",
            &labels,
            picked,
            move |app, n, _| app.go(go(TABS[n].0)),
        )));
    let body = match tab {
        WorkTab::Overview => overview::view(app, t, w, id, &intel),
        WorkTab::Handoff => handoff::view(app, t, w, id),
        WorkTab::Context => context::view(app, t, w, id, known.as_ref(), layer),
        WorkTab::Sessions => sessions::view(app, t, w, id, layer),
    };
    if let Some(r) = &w.remove {
        layer.extend(ask(t, r));
    }
    col()
        .key(format!("project {id}"))
        .grow(1.0)
        .w(0.0)
        .h_full()
        .min_h(0.0)
        .child(head)
        .child(
            col()
                .key(labels[picked])
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .child(body),
        )
}

/// The scrolling part below the head.
pub fn page(t: &Theme, key: &str, parts: impl IntoIterator<Item = El>) -> El {
    col()
        .key(key)
        .w_full()
        .h_full()
        .fill(if t.glass {
            rune::Color::TRANSPARENT
        } else {
            t.bg
        })
        .scroll(rune::ScrollSpec::default())
        .child(
            col()
                .w_full()
                .max_w(1180.0)
                .px(28.0)
                .pt(18.0)
                .pb(48.0)
                .gap(16.0)
                .children(parts),
        )
}

fn ask(t: &Theme, r: &Remove) -> Vec<El> {
    let place = r.project.root_path.as_deref().unwrap_or("");
    let mut body = vec![widgets::body(
        t,
        format!(
            "This removes {} ({place}) and all its indexed sessions from Palinex.",
            r.project.name
        ),
    )];
    body.extend([
        "Files in the project folder are not deleted or changed.",
        "The agents' own log files are not deleted. You can restore the project from Settings later, then run Rescan.",
        "New scans skip this project until you restore it.",
    ].map(|s| row().w_full().gap(8.0).child(widgets::body(t, "•")).child(widgets::body(t, s).grow(1.0).w(0.0))));
    if let Some(e) = &r.error {
        body.push(widgets::body(t, e.clone()).color(t.bad));
    }
    let close = |app: &mut App, _: &mut rune::Tx| {
        let w = work(app);
        if !w.remove.as_ref().is_some_and(|r| r.busy) {
            w.remove = None;
        }
    };
    float::confirm(
        t,
        "remove project",
        "Remove project from indexing?",
        body,
        (
            if r.busy {
                "Removing…"
            } else {
                "Remove from index"
            },
            Look::Danger,
        ),
        r.busy,
        |app, _| state::remove(app),
        close,
    )
}
