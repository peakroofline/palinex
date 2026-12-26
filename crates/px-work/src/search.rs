//! Results: projects, sessions and known fixes.

use px_ui::route::SessionJump;
use px_ui::theme::size;
use px_ui::widgets::{self, Look};
use px_ui::{App, Route, Theme, WorkFilter, api, fmt};
use rune::{El, TextHighlight, col, memo, row, text};
use serde::Deserialize;

use crate::state::{self, Project, Status};
use crate::words::{MONO, heading, link, mark, snippet};

#[derive(Default, Deserialize)]
#[serde(default)]
struct Found {
    sessions: Vec<Hit>,
    projects: Vec<Project>,
    fixes: Vec<Fix>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Hit {
    session_id: String,
    session_title: Option<String>,
    source_name: String,
    project_name: Option<String>,
    primary_model: Option<String>,
    started_at: Option<String>,
    seq: Option<i64>,
    snippet: Option<String>,
    matches: i64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Fix {
    classification: String,
    project_name: Option<String>,
    timestamp: Option<String>,
    session_id: Option<String>,
    snippet: String,
    command: Option<String>,
}

fn path(f: &WorkFilter) -> String {
    let q = f.q.trim();
    "/api/work/search?".to_string()
        + &api::params(&[
            ("q", (!q.is_empty()).then(|| q.to_string())),
            ("agent", f.agent.clone()),
            ("model", f.model.clone()),
            ("project", f.project.map(|p| p.to_string())),
            ("from", f.from.clone()),
            ("to", f.to.clone()),
        ])
}

fn open(app: &mut App, id: &str, seq: Option<i64>) {
    app.slot_mut::<SessionJump>().0 = seq;
    app.go(Route::Session(id.to_string()));
}

pub fn view(app: &App, t: &Theme, filter: &WorkFilter) -> El {
    let path = path(filter);
    let answer = app.query::<Found>(&path);
    let q = filter.q.trim();
    let what = if q.is_empty() {
        "Sessions that match these filters".to_string()
    } else {
        format!("Results for “{q}”")
    };
    let mut parts = vec![
        row()
            .w_full()
            .center_y()
            .gap(12.0)
            .child(widgets::title(t, "Search"))
            .child(widgets::muted(t, what).grow(1.0).w(0.0).truncate())
            .child(widgets::button(
                t,
                "clear search",
                "Clear search",
                Look::Quiet,
                |app, _| state::clear(app, false),
            )),
    ];
    match (&answer.data, &answer.error) {
        (None, Some(e)) => parts.push(widgets::failed(t, e, path)),
        (None, None) => {
            parts.extend((0..6).map(|i| widgets::card_loading(t, 92.0).key(format!("loading {i}"))))
        }
        (Some(f), _) if f.sessions.is_empty() && f.projects.is_empty() && f.fixes.is_empty() => {
            let head = if q.is_empty() {
                "No projects, sessions or fixes match.".to_string()
            } else {
                format!("No projects, sessions or fixes match “{q}”.")
            };
            parts.push(widgets::empty(
                t,
                &head,
                "Try fewer words, or clear a filter.",
                None,
            ));
        }
        (Some(f), _) => {
            let status = state::status(app);
            if !f.projects.is_empty() {
                parts.push(
                    col()
                        .key("projects")
                        .w_full()
                        .gap(8.0)
                        .child(widgets::heading(t, "Projects"))
                        .children(f.projects.iter().map(|p| project(t, p))),
                );
            }
            if !f.sessions.is_empty() {
                parts.push(
                    col()
                        .key("sessions")
                        .w_full()
                        .gap(8.0)
                        .child(widgets::heading(
                            t,
                            format!("Sessions ({})", f.sessions.len()),
                        ))
                        .children(f.sessions.iter().map(|h| {
                            memo(
                                format!("hit {}", h.session_id),
                                (
                                    t.dark,
                                    &h.snippet,
                                    h.matches,
                                    &h.session_title,
                                    status.label(&h.source_name),
                                ),
                                || hit(t, h, &status),
                            )
                        })),
                );
            }
            if !f.fixes.is_empty() {
                parts.push(
                    col()
                        .key("fixes")
                        .w_full()
                        .gap(8.0)
                        .child(widgets::heading(t, "Known fixes and commands"))
                        .children(f.fixes.iter().enumerate().map(|(i, x)| fix(t, i, x))),
                );
            }
        }
    }
    widgets::page(t, "results", parts).w(0.0)
}

/// One result that opens something.
fn result(t: &Theme, key: String, label: String, press: impl Fn(&mut App) + 'static) -> El {
    widgets::card(t)
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .gap(6.0)
        .padding(14.0)
        .hover(t.hover)
        .on_press(press)
}

fn project(t: &Theme, p: &Project) -> El {
    let (id, name) = (p.id, heading(&p.name));
    let facts = format!(
        "{} · {} tokens",
        fmt::count(p.sessions, "session"),
        fmt::compact(p.total_tokens)
    );
    result(t, format!("project {id}"), name.clone(), move |app| {
        state::open_project(app, id)
    })
    .child(
        row()
            .w_full()
            .gap(10.0)
            .center_y()
            .child(mark(t, &name))
            .child(widgets::strong(t, name))
            .child(
                text(p.root_path.clone().unwrap_or_default())
                    .font(MONO)
                    .color(t.muted)
                    .truncate()
                    .grow(1.0)
                    .w(0.0),
            )
            .child(widgets::muted(t, facts)),
    )
}

fn hit(t: &Theme, h: &Hit, status: &Status) -> El {
    let title = heading(h.session_title.as_deref().unwrap_or(&h.session_id));
    let mut facts = vec![status.label(&h.source_name).to_string()];
    facts.extend(h.project_name.clone());
    facts.extend(h.primary_model.clone());
    facts.extend(h.started_at.as_deref().map(fmt::short_date));
    if h.matches > 1 {
        facts.push(format!("{} matches", h.matches));
    }
    let (id, seq) = (h.session_id.clone(), h.seq);
    let mut c = result(
        t,
        format!("hit {}", h.session_id),
        title.clone(),
        move |app| open(app, &id, seq),
    )
    .child(widgets::strong(t, title).truncate())
    .child(widgets::muted(t, facts.join(" · ")).truncate());
    if let Some(raw) = h.snippet.as_deref().filter(|s| !s.is_empty()) {
        let (words, marks) = snippet(raw);
        c = c.child(
            text(words)
                .font(size::BODY)
                .color(t.text_2)
                .wrap_anywhere()
                .max_lines(3)
                .text_highlights(
                    marks
                        .into_iter()
                        .map(|r| TextHighlight::new(r, t.warn.alpha(0.32))),
                ),
        );
    }
    c
}

fn fix(t: &Theme, i: usize, x: &Fix) -> El {
    let mut facts = vec![
        x.project_name
            .clone()
            .unwrap_or_else(|| "all projects".into()),
    ];
    facts.extend(x.timestamp.as_deref().map(fmt::short_date));
    let mut head = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .child(widgets::pill(x.classification.replace('_', " "), t.text_2))
        .child(widgets::muted(t, facts.join(" · ")).grow(1.0));
    if let Some(id) = x.session_id.clone() {
        head = head.child(link(
            t,
            &format!("fix {i}"),
            "Open session →",
            move |app, _| open(app, &id, None),
        ));
    }
    let mut c = widgets::card(t).padding(14.0).gap(8.0).child(head).child(
        widgets::body(t, x.snippet.clone())
            .selectable(true)
            .wrap_anywhere(),
    );
    if let Some(command) = x.command.as_ref().filter(|c| **c != x.snippet) {
        c = c.child(
            text(command.clone())
                .font(MONO)
                .color(t.text)
                .wrap_anywhere()
                .selectable(true),
        );
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_search_sends_every_filter() {
        let f = WorkFilter {
            q: " a&b ".into(),
            agent: Some("codex".into()),
            project: Some(3),
            from: Some("2026-01-02".into()),
            ..WorkFilter::default()
        };
        assert_eq!(
            path(&f),
            "/api/work/search?q=a%26b&agent=codex&project=3&from=2026-01-02"
        );
    }
}
