//! The search with its filters, and the list of projects.

use std::rc::Rc;

use px_ui::theme::{digits, size};
use px_ui::widgets::{self, Look};
use px_ui::{App, Theme, WorkFilter, float, fmt, icons};
use rune::{El, GrowthSpec, Key, KeyEvent, ScrollSpec, TextEdit, col, memo, row, text};
use rune_kit::{ScrollBar, TextInput};
use serde::Deserialize;

use crate::state::{self, Project, Work, work};
use crate::words::{MONO, heading, mark};

#[derive(Default, Deserialize)]
#[serde(default)]
struct Filters {
    sources: Vec<Named>,
    models: Vec<Named>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Named {
    name: String,
    sessions: i64,
}

/// Every word has to be in the name, the folder or the language.
fn matching(projects: &[Project], words: &str, by_name: bool, up: bool) -> Vec<Project> {
    let words: Vec<String> = words
        .to_lowercase()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let mut found: Vec<Project> = projects
        .iter()
        .filter(|p| {
            let all = format!(
                "{} {} {}",
                p.name,
                p.root_path.as_deref().unwrap_or(""),
                p.primary_language.as_deref().unwrap_or("")
            )
            .to_lowercase();
            words.iter().all(|w| all.contains(w))
        })
        .cloned()
        .collect();
    if by_name {
        found.sort_by_key(|p| p.name.to_lowercase())
    } else {
        found.sort_by_key(|p| p.sessions)
    }
    if !up {
        found.reverse();
    }
    found
}

pub fn view(
    app: &App,
    t: &Rc<Theme>,
    w: &Work,
    filter: &WorkFilter,
    picked: Option<i64>,
    only_search: bool,
    layer: &mut Vec<El>,
) -> El {
    let answer = app.query::<Vec<Project>>("/api/projects");
    let projects = answer.data.clone().unwrap_or_default();
    let status = state::status(app);
    let choices = app
        .query::<Filters>("/api/work/filters")
        .data
        .unwrap_or_default();

    let field = |edit: &TextEdit, hint: &str, label: &str, lens: fn(&mut Work) -> &mut TextEdit| {
        TextInput::new(edit)
            .placeholder(hint)
            .label(label)
            .width(None)
            .on_edit(move |app: &mut App| lens(work(app)))
            .on_change(state::typed)
            .on_submit(|app: &mut App, _| state::search_now(app))
    };
    let half = |e: El| col().grow(1.0).w(0.0).child(e);
    let mut choice = |key: &'static str,
                      label: &str,
                      all: &str,
                      options: Vec<(String, String)>,
                      now: Option<String>,
                      pick: fn(&mut WorkFilter, Option<String>)| {
        let mut list = vec![(String::new(), all.to_string())];
        list.extend(options);
        half(
            float::select(
                t,
                key,
                label,
                &list,
                now.as_deref().unwrap_or(""),
                w.menu == Some(key),
                move |app, open| work(app).menu = open.then_some(key),
                move |app, id, _| {
                    let id = (!id.is_empty()).then(|| id.to_string());
                    state::pick(app, |f| pick(f, id))
                },
                layer,
            )
            .w_full()
            .min_w(0.0),
        )
    };
    let agents = choice(
        "agent",
        "Filter by agent",
        "All agents",
        choices
            .sources
            .iter()
            .map(|s| {
                (
                    s.name.clone(),
                    format!("{} ({})", status.label(&s.name), s.sessions),
                )
            })
            .collect(),
        filter.agent.clone(),
        |f, v| f.agent = v,
    );
    let models = choice(
        "model",
        "Filter by model",
        "All models",
        choices
            .models
            .iter()
            .map(|m| (m.name.clone(), m.name.clone()))
            .collect(),
        filter.model.clone(),
        |f, v| f.model = v,
    );
    let in_project = choice(
        "project",
        "Filter by project",
        "All projects",
        projects
            .iter()
            .map(|p| (p.id.to_string(), heading(&p.name)))
            .collect(),
        filter.project.map(|p| p.to_string()),
        |f, v| f.project = v.and_then(|v| v.parse().ok()),
    );
    let dates = row()
        .w_full()
        .gap(8.0)
        .child(half(
            field(&w.from, "From 2026-01-31", "Sessions from date", |w| {
                &mut w.from
            })
            .build(&t.kit),
        ))
        .child(half(
            field(&w.to, "To 2026-01-31", "Sessions to date", |w| &mut w.to).build(&t.kit),
        ));
    let search = field(
        &w.text,
        "Search projects, sessions and fixes…",
        "Search projects, sessions and fixes",
        |w| &mut w.text,
    )
    .leading_icon(&icons::SEARCH);
    let search = if w.text.text.is_empty() {
        search
    } else {
        search.clear_button()
    };
    let mut head = col().w_full().px(14.0).pb(12.0).gap(8.0).child(
        row()
            .w_full()
            .center_y()
            .child(widgets::heading(t, "Projects").grow(1.0))
            .child(
                text(fmt::count(projects.len() as i64, "project"))
                    .font(digits(size::SMALL))
                    .color(t.muted),
            ),
    );
    let mut fields = col().w_full().gap(8.0);
    if only_search {
        fields = fields
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .child(agents)
                    .child(models)
                    .child(in_project),
            )
            .child(dates);
    } else {
        fields = fields
            .child(row().w_full().gap(8.0).child(agents).child(models))
            .child(row().w_full().child(in_project))
            .child(dates);
    }
    let bad = |e: &TextEdit| !e.text.trim().is_empty() && state::date(&e.text).is_none();
    if bad(&w.from) || bad(&w.to) {
        fields = fields.child(
            text("Write dates as 2026-01-31.")
                .font(size::CAPTION)
                .color(t.warn),
        );
    }
    let chips = chips(t, &status, &projects, filter);
    if !chips.is_empty() {
        fields = fields.child(row().child(widgets::button(
            t,
            "clear filters",
            "Clear filters",
            Look::Quiet,
            |app, _| state::clear(app, true),
        )));
    }
    let open = w.filters_open;
    let toggle = widgets::filters_button(t, open, chips.len(), |app, _| {
        let w = work(app);
        w.filters_open = !w.filters_open;
        w.menu = None;
    });
    head = head.child(
        col()
            .w_full()
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(half(search.build(&t.kit).key("search")))
                    .child(toggle),
            )
            .child(widgets::filters(open, fields, chips)),
    );
    let pane = col().key("projects").pt(68.0);
    if only_search {
        return pane.child(head);
    }

    let shown = matching(&projects, &w.text.text, w.sort_by_name, w.sort_up);
    let sort = |key: &str, label: &str, name: bool| {
        let on = w.sort_by_name == name;
        let label = format!(
            "{label}{}",
            if !on {
                ""
            } else if w.sort_up {
                " ↑"
            } else {
                " ↓"
            }
        );
        row()
            .key(key)
            .role("button")
            .label(label.clone())
            .focusable(true)
            .h(24.0)
            .px(4.0)
            .center_y()
            .radius(6.0)
            .hover(t.text.alpha(0.06))
            .on_press(move |app: &mut App| {
                let w = work(app);
                w.sort_up = if on { !w.sort_up } else { name };
                w.sort_by_name = name;
            })
            .child(text(label).font(size::CAPTION).color(t.muted))
    };
    let names = row()
        .w_full()
        .px(14.0)
        .pb(4.0)
        .justify_between()
        .child(sort("by name", "Project", true))
        .child(sort("by sessions", "Sessions", false));
    let list = match (&answer.data, &answer.error) {
        (None, Some(e)) => col().px(14.0).child(widgets::failed(t, e, "/api/projects")),
        (None, None) => col().px(20.0).pt(8.0).gap(22.0).children((0..5).map(|_| {
            col()
                .gap(7.0)
                .child(widgets::skeleton(t, 140.0, 13.0))
                .child(widgets::skeleton(t, 210.0, 11.0))
        })),
        (Some(all), _) if all.is_empty() => widgets::empty(
            t,
            "No projects indexed yet.",
            "Rescan local data to get started.",
            None,
        )
        .px(14.0),
        _ if shown.is_empty() => widgets::empty(
            t,
            "No project name or folder matches.",
            "Sessions and fixes can still match.",
            None,
        )
        .px(14.0),
        _ => {
            let (theme, rows) = (t.clone(), Rc::new(shown));
            let (keyed, moved) = (rows.clone(), rows.clone());
            let items = col()
                .key("items")
                .w_full()
                .px(8.0)
                .growth(GrowthSpec::default())
                .virtual_rows(
                    rows.len(),
                    56.0,
                    move |_: &App, i| keyed[i].id.to_string().into(),
                    move |_: &App, i| {
                        let (p, on) = (&rows[i], picked == Some(rows[i].id));
                        memo(
                            p.id.to_string(),
                            (on, theme.dark, &p.name, &p.root_path, p.sessions),
                            || line(&theme, p, on),
                        )
                    },
                );
            col()
                .key("list")
                .w_full()
                .h_full()
                .scroll(ScrollSpec::default())
                .on_key(move |app: &mut App, e: &KeyEvent, tx| {
                    let step: isize = match e.key {
                        Key::Down => 1,
                        Key::Up => -1,
                        _ => return false,
                    };
                    let at = moved
                        .iter()
                        .position(|p| Some(p.id) == picked)
                        .map_or(0, |at| at.saturating_add_signed(step))
                        .min(moved.len() - 1);
                    tx.scroll_into_view_in("list", moved[at].id.to_string());
                    state::open_project(app, moved[at].id);
                    true
                })
                .child(items)
                .scroll_bar(&t.kit)
        }
    };
    pane.h_full()
        .min_h(0.0)
        .border_sides([0.0, 1.0, 0.0, 0.0], t.border)
        .child(head)
        .child(names)
        .child(col().w_full().grow(1.0).min_h(0.0).child(list))
}

/// One chip for each filter that is on, besides the words.
fn chips(t: &Theme, status: &state::Status, projects: &[Project], f: &WorkFilter) -> Vec<El> {
    let mut on = Vec::new();
    let mut chip = |key: &str, label: String, clear: fn(&mut App)| {
        on.push(widgets::filter_chip(t, key, &label, move |app, _| {
            clear(app)
        }))
    };
    if let Some(agent) = &f.agent {
        chip("agent", status.label(agent).to_string(), |app| {
            state::pick(app, |f| f.agent = None)
        });
    }
    if let Some(model) = &f.model {
        chip("model", model.clone(), |app| {
            state::pick(app, |f| f.model = None)
        });
    }
    if let Some(id) = f.project {
        let project = projects.iter().find(|p| p.id == id);
        let name = project.map_or("One project".into(), |p| heading(&p.name));
        chip("project", name, |app| {
            state::pick(app, |f| f.project = None)
        });
    }
    if let Some(from) = &f.from {
        chip("from", format!("From {from}"), |app| {
            work(app).from = TextEdit::default();
            state::search_now(app)
        });
    }
    if let Some(to) = &f.to {
        chip("to", format!("To {to}"), |app| {
            work(app).to = TextEdit::default();
            state::search_now(app)
        });
    }
    on
}

fn line(t: &Theme, p: &Project, on: bool) -> El {
    let (id, name) = (p.id, heading(&p.name));
    let folder = p.root_path.clone().unwrap_or_default();
    row()
        .role("button")
        .label(name.clone())
        .focusable(true)
        .w_full()
        .h(54.0)
        .px(8.0)
        .gap(10.0)
        .center_y()
        .radius(10.0)
        .fill(if on {
            t.selected
        } else {
            rune::Color::TRANSPARENT
        })
        .hover(t.text.alpha(0.05))
        .on_press(move |app: &mut App| state::open_project(app, id))
        .child(mark(t, &name))
        .child(
            col()
                .grow(1.0)
                .w(0.0)
                .gap(3.0)
                .child(widgets::strong(t, name).truncate())
                .child(
                    text(folder.clone())
                        .font(MONO)
                        .color(t.muted)
                        .truncate()
                        .help(folder),
                ),
        )
        .child(
            text(fmt::number(p.sessions as f64))
                .font(digits(size::BODY))
                .color(t.text_2),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projects_match_every_word_and_sort() {
        let p = |id, name: &str, sessions| Project {
            id,
            name: name.into(),
            root_path: Some(format!("/seed/{name}")),
            sessions,
            ..Project::default()
        };
        let all = [
            p(1, "web-console", 6),
            p(2, "acme-api", 21),
            p(3, "Acme-web", 3),
        ];
        let ids = |found: Vec<Project>| found.iter().map(|p| p.id).collect::<Vec<_>>();
        assert_eq!(ids(matching(&all, "", false, false)), [2, 1, 3]);
        assert_eq!(ids(matching(&all, "", true, true)), [2, 3, 1]);
        assert_eq!(ids(matching(&all, "seed WEB", false, true)), [3, 1]);
        assert_eq!(ids(matching(&all, "web api", false, true)), [] as [i64; 0]);
    }
}
