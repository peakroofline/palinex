//! One list of problems with their fixes.

use std::collections::HashSet;

use px_ui::data::Project;
use px_ui::doctor::{self, Action, Evidence, Problem};
use px_ui::route::CompareTab;
use px_ui::widgets::{self, Look};
use px_ui::{App, Route, Theme, float, fmt, motion};
use rune::{El, Tx, col, el, row, text};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{caption, go_context, go_session, link, projects, scanning};

#[derive(Default)]
pub struct FixesState {
    pub project: Option<i64>,
    choosing: bool,
    pub all: bool,
    /// Problems that show how they were measured.
    pub open: HashSet<String>,
    busy: bool,
}

fn state(app: &mut App) -> &mut FixesState {
    app.slot_mut()
}

const SHOWN: usize = 8;

pub fn view(t: &Theme, app: &App, page: &mut Vec<El>, layer: &mut Vec<El>) {
    let none = FixesState::default();
    let s = app.slot::<FixesState>().unwrap_or(&none);
    let found = doctor::list(app, s.project);
    let count = found.problems.as_ref().map_or(0, |p| p.len());
    let mut bar = row().w_full().flex_wrap().gaps(8.0, 12.0).center_y().child(
        float::select(
            t,
            "doctor project",
            "Project",
            &projects(app),
            &s.project.map_or(String::new(), |id| id.to_string()),
            s.choosing,
            |app, open| state(app).choosing = open,
            |app, id, _| state(app).project = id.parse().ok(),
            layer,
        )
        .w(200.0),
    );
    if let Some(list) = found.problems.as_ref().filter(|p| !p.is_empty()) {
        bar = bar.child(widgets::muted(t, summary(list)));
    }
    page.push(
        bar.child(el().grow(1.0)).child(
            widgets::button(
                t,
                "check again",
                if found.loading {
                    "Checking…"
                } else {
                    "Check again"
                },
                Look::Plain,
                |app, _| refresh(app),
            )
            .disabled(found.loading),
        ),
    );

    if let Some(error) = &found.error {
        page.push(widgets::failed(t, error, ""));
    }
    let Some(list) = found.problems else {
        if found.error.is_none() {
            page.push(widgets::muted(
                t,
                "Looking for repeated problems in your history…",
            ));
            page.extend([
                widgets::card_loading(t, 210.0),
                widgets::card_loading(t, 210.0),
            ]);
        }
        return;
    };
    if list.is_empty() {
        let title = if scanning(app) {
            "Palinex is still reading your history"
        } else {
            "No repeated problems found"
        };
        page.push(widgets::card(t).child(widgets::empty(t, title, "Doctor reads your agent sessions and looks for tests that keep failing, files that are read again and again, broken setup steps and answers that were cut off. It needs several sessions in a project to see a pattern.", None)));
        return;
    }
    let shown = if s.all { count } else { count.min(SHOWN) };
    // The first problem with an action has the main button of the page.
    let first = list.iter().position(|p| p.action.is_some());
    page.extend(
        list[..shown]
            .iter()
            .enumerate()
            .map(|(i, p)| problem(t, p, first == Some(i), s)),
    );
    if shown < count {
        page.push(row().child(link(
            t,
            "more problems",
            &format!("Show {} more", count - shown),
            |app, _| state(app).all = true,
        )));
    }
}

/// "2 problems to fix · 1 to keep an eye on"
fn summary(list: &[Problem]) -> String {
    let urgent = list.iter().filter(|p| p.urgent).count();
    let rest = if urgent < list.len() {
        format!(" · {} to keep an eye on", list.len() - urgent)
    } else {
        String::new()
    };
    format!("{} to fix{rest}", fmt::count(urgent as i64, "problem"))
}

fn refresh(app: &mut App) {
    app.api.refresh("/api/remediation");
    app.api.refresh("/api/diagnostics");
}

fn problem(t: &Theme, p: &Problem, main: bool, s: &FixesState) -> El {
    let about = [&*p.kind, &*p.project]
        .into_iter()
        .filter(|x| !x.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let part = |name: &'static str, value: &str| {
        row()
            .w_full()
            .items_start()
            .gap(14.0)
            .child(widgets::muted(t, name).w(104.0))
            .child(
                widgets::body(t, value.to_string())
                    .grow(1.0)
                    .w(0.0)
                    .selectable(true),
            )
    };
    let mut card = widgets::card(t)
        .key(p.key.clone())
        .transition(motion::row())
        .child(
            row()
                .center_y()
                .gap(10.0)
                .child(widgets::pill(
                    if p.urgent {
                        "Fix this"
                    } else {
                        "Keep an eye on"
                    },
                    if p.urgent { t.warn } else { t.muted },
                ))
                .child(widgets::muted(t, about)),
        )
        .child(widgets::heading(t, p.title.clone()).wrap())
        .child(part("What happens", &p.what));
    if !p.fix.is_empty() {
        card = card.child(part("How to fix it", &p.fix));
    }
    if !p.check.is_empty() {
        card = card.child(part("How to check", &p.check));
    }
    if let Some((status, words)) = &p.followup {
        card = card.child(part("Since then", &followup(status, words)));
    }

    let mut buttons = row().w_full().flex_wrap().gaps(8.0, 8.0).center_y().pt(4.0);
    if let Some(action) = p.action {
        let project = p.project_id;
        buttons = buttons.child(widgets::button(
            t,
            "act",
            action.label(),
            if main { Look::Main } else { Look::Plain },
            move |app, _| act(app, action, project),
        ));
    }
    for (i, place) in p.evidence.iter().take(3).enumerate() {
        let (label, place) = (
            if i == 0 {
                "Open a session".to_string()
            } else {
                format!("Example {}", i + 1)
            },
            place.clone(),
        );
        buttons = buttons.child(widgets::button(
            t,
            &format!("place {i}"),
            &label,
            Look::Plain,
            move |app, _| open(app, &place),
        ));
    }
    if !p.fix.is_empty() {
        let fix = p.fix.clone();
        buttons = buttons.child(widgets::button(
            t,
            "copy",
            "Copy the fix",
            Look::Quiet,
            move |_, tx| {
                tx.copy_then(fix.clone(), |app: &mut App, done, tx| {
                    app.toast(
                        if done.is_ok() {
                            "Copied."
                        } else {
                            "Could not copy."
                        },
                        done.is_err(),
                        tx,
                    );
                })
            },
        ));
    }
    if let Some(id) = &p.recommendation {
        let id = id.clone();
        buttons = buttons.child(
            widgets::button(t, "dismiss", "Dismiss", Look::Quiet, move |app, _| {
                dismiss(app, &id)
            })
            .disabled(s.busy),
        );
    }
    card = card.child(buttons);
    if p.more.is_empty() {
        return card;
    }
    let (key, opened) = (p.key.clone(), s.open.contains(&p.key));
    card = card.child(row().child(link(
        t,
        "measured",
        if opened {
            "Hide how this was measured"
        } else {
            "How this was measured"
        },
        move |app, _| {
            let open = &mut state(app).open;
            if !open.remove(&key) {
                open.insert(key.clone());
            }
        },
    )));
    let mut more = col()
        .key("more")
        .w_full()
        .gap(8.0)
        .animated_height_auto(opened, motion::REFLOW);
    if opened {
        more = more.child(
            text(p.more.clone())
                .font(px_ui::theme::size::SMALL)
                .color(t.muted)
                .wrap()
                .w_full()
                .selectable(true),
        );
        if let Some(id) = &p.recommendation {
            let id = id.clone();
            more = more.child(
                row()
                    .center_y()
                    .gap(10.0)
                    .child(
                        widgets::button(
                            t,
                            "follow up",
                            "Compare with new sessions",
                            Look::Plain,
                            move |app, _| follow_up(app, &id),
                        )
                        .disabled(s.busy),
                    )
                    .child(caption(
                        "Looks if it got better since Palinex found it.",
                        t.muted,
                    )),
            );
        }
    }
    card.child(more)
}

fn followup(status: &str, words: &str) -> String {
    let result = match status {
        "improved" => "It got better.",
        "unchanged" => "Nothing changed.",
        "regressed" => "It got worse.",
        _ => "There are not enough new sessions yet.",
    };
    format!("{result} {words}").trim().into()
}

fn act(app: &mut App, action: Action, project: Option<i64>) {
    if action == Action::CompareModels {
        return app.go(Route::Compare(CompareTab::Run));
    }
    let latest = |app: &App| {
        app.query::<Vec<Project>>("/api/projects")
            .data?
            .iter()
            .max_by(|a, b| a.last_active.cmp(&b.last_active))
            .map(|p| p.id)
    };
    let project = project
        .or(app.slot::<FixesState>().and_then(|s| s.project))
        .or_else(|| latest(app));
    go_context(app, project);
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Place {
    session_id: String,
    seq: Option<i64>,
}

fn open(app: &mut App, place: &Evidence) {
    match place {
        Evidence::Session(id) => go_session(app, id, None),
        Evidence::Event(event) => {
            app.api
                .get::<Place>(
                    format!("/api/events/{event}/session"),
                    |app, tx, answer| match answer {
                        Ok(place) => go_session(app, &place.session_id, place.seq),
                        Err(e) => app.toast(
                            format!("Could not open this evidence: {}", e.message),
                            true,
                            tx,
                        ),
                    },
                )
        }
    }
}

fn path(id: &str, what: &str) -> String {
    format!("/api/remediation/{}/{what}", px_ui::api::encode(id))
}

fn dismiss(app: &mut App, id: &str) {
    state(app).busy = true;
    app.api.post::<Value>(
        path(id, "state"),
        &json!({ "state": "dismissed" }),
        |app, tx, answer| {
            state(app).busy = false;
            match answer {
                Ok(_) => {
                    refresh(app);
                    app.toast("Problem dismissed.", false, tx);
                }
                Err(e) => app.toast(
                    format!("Could not dismiss this problem: {}", e.message),
                    true,
                    tx,
                ),
            }
        },
    );
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Assessment {
    status: String,
    summary: String,
}

fn follow_up(app: &mut App, id: &str) {
    state(app).busy = true;
    app.api.post::<Assessment>(
        path(id, "followup"),
        &json!({}),
        |app, tx: &mut Tx, answer| {
            state(app).busy = false;
            match answer {
                Ok(a) => {
                    refresh(app);
                    app.toast(followup(&a.status, &a.summary), false, tx);
                }
                Err(e) => app.toast(format!("Could not compare: {}", e.message), true, tx),
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_summary_leaves_out_what_is_not_there() {
        let p = |urgent| Problem {
            key: String::new(),
            recommendation: None,
            urgent,
            count: 0.0,
            kind: String::new(),
            project_id: None,
            project: String::new(),
            title: String::new(),
            what: String::new(),
            fix: String::new(),
            check: String::new(),
            more: String::new(),
            evidence: vec![],
            action: None,
            followup: None,
        };
        assert_eq!(
            summary(&[p(true), p(true), p(false)]),
            "2 problems to fix · 1 to keep an eye on"
        );
        assert_eq!(summary(&[p(true)]), "1 problem to fix");
    }
}
