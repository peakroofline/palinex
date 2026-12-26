//! The sessions of one project.

use std::rc::Rc;
use std::time::Duration;

use px_ui::theme::{digits, size};
use px_ui::widgets::{self, Look};
use px_ui::{App, Route, Theme, api, float, fmt, models};
use rune::{El, GrowthSpec, ScrollSpec, TextEdit, col, el, memo, row, text};
use rune_kit::{ScrollBar, TextInput};
use serde::Deserialize;

use crate::state::{self, Work, work};
use crate::words::heading;

const PAGE: usize = 100;
const SORTS: [(&str, &str); 4] = [
    ("", "Newest"),
    ("cost", "Highest cost"),
    ("tokens", "Most tokens"),
    ("errors", "Most errors"),
];

#[derive(Default)]
pub struct Sessions {
    text: TextEdit,
    asked: String,
    run: u64,
    sort: String,
    project: Option<i64>,
    offset: usize,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Session {
    id: String,
    title: Option<String>,
    started_at: Option<String>,
    primary_model: Option<String>,
    source_name: String,
    estimated_cost_usd: f64,
    unpriced: bool,
}

fn path(s: &Sessions, id: i64) -> String {
    let some = |s: &str| (!s.is_empty()).then(|| s.to_string());
    let offset = if s.project == Some(id) { s.offset } else { 0 };
    // One more than shows, to know whether there is a next page.
    "/api/sessions?".to_string()
        + &api::params(&[
            ("project_id", Some(id.to_string())),
            ("limit", Some((PAGE + 1).to_string())),
            ("offset", (offset > 0).then(|| offset.to_string())),
            ("q", some(&s.asked)),
            ("sort", some(&s.sort)),
        ])
}

pub fn view(app: &App, t: &Rc<Theme>, w: &Work, id: i64, layer: &mut Vec<El>) -> El {
    let s = &w.sessions;
    let path = path(s, id);
    let offset = if s.project == Some(id) { s.offset } else { 0 };
    let answer = app.query::<Vec<Session>>(&path);
    let sorts: Vec<_> = SORTS
        .iter()
        .map(|(id, label)| (id.to_string(), label.to_string()))
        .collect();
    let search = TextInput::new(&s.text)
        .placeholder("Title or model")
        .label("Filter sessions by title or model")
        .width(Some(240.0))
        .on_edit(|app: &mut App| &mut work(app).sessions.text)
        .on_change(|app: &mut App, _| {
            let s = &mut work(app).sessions;
            s.run += 1;
            let run = s.run;
            app.api.later(Duration::from_millis(250), move |app, _| {
                let s = &mut work(app).sessions;
                if s.run == run {
                    s.asked = s.text.text.trim().into();
                    s.offset = 0;
                }
            });
        })
        .build(&t.kit);
    let sort = float::select(
        t,
        "sort",
        "Sort sessions",
        &sorts,
        &s.sort,
        w.menu == Some("sort"),
        |app, open| work(app).menu = open.then_some("sort"),
        |app, id, _| {
            let s = &mut work(app).sessions;
            s.sort = id.into();
            s.offset = 0;
        },
        layer,
    )
    .w(150.0);
    let head = row()
        .w_full()
        .flex_wrap()
        .center_y()
        .gap(10.0)
        .child(widgets::heading(t, "Project sessions"))
        .child(el().grow(1.0))
        .child(search)
        .child(sort);
    let count = answer.data.as_ref().map_or(0, |d| d.len().min(PAGE));
    let cells = |a: El, b: El, c: El, d: El, e: El| {
        row()
            .w_full()
            .center_y()
            .gap(12.0)
            .px(10.0)
            .child(a.grow(1.0).w(0.0))
            .child(b.w(110.0))
            .child(c.w(170.0))
            .child(d.w(120.0))
            .child(row().w(74.0).justify_end().child(e))
    };
    let name = |s: &str| widgets::muted(t, s.to_string());
    let names = cells(
        name("Session"),
        name("Started"),
        name("Model"),
        name("Agent"),
        name("Cost").help("Estimate at API list prices, not your bill."),
    )
    .h(28.0);
    let list = match (&answer.data, &answer.error) {
        (None, Some(e)) => widgets::failed(t, e, path),
        (None, None) => col()
            .w_full()
            .gap(22.0)
            .pt(12.0)
            .px(10.0)
            .children((0..8).map(|n| widgets::skeleton(t, 420.0 - 30.0 * (n % 3) as f32, 14.0))),
        (Some(d), _) if d.is_empty() && !s.asked.is_empty() => {
            widgets::empty(t, "No sessions match.", "Try fewer words.", None)
        }
        (Some(d), _) if d.is_empty() => widgets::empty(
            t,
            "No sessions for this project yet.",
            "Rescan after you use an agent in its folder.",
            None,
        ),
        (Some(d), _) => {
            let (keys, rows, theme, status) = (d.clone(), d.clone(), t.clone(), state::status(app));
            let items = col()
                .key("items")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    count,
                    38.0,
                    move |_: &App, i| keys[i].id.clone().into(),
                    move |_: &App, i| {
                        let (s, t) = (&rows[i], &theme);
                        let agent = status.label(&s.source_name);
                        memo(
                            &s.id,
                            (
                                t.dark,
                                &s.title,
                                &s.started_at,
                                &s.primary_model,
                                &agent,
                                s.estimated_cost_usd.to_bits(),
                            ),
                            || {
                                let id = s.id.clone();
                                let title = heading(s.title.as_deref().unwrap_or(&s.id));
                                let model = s.primary_model.as_deref().unwrap_or("unknown");
                                let cost = match (s.unpriced, s.estimated_cost_usd) {
                                    (true, c) if c > 0.0 => fmt::usd(c) + "+",
                                    (true, _) => "no price".into(),
                                    (_, c) => fmt::usd(c),
                                };
                                let quiet = |s: String| {
                                    text(s).font(digits(size::SMALL)).color(t.text_2).truncate()
                                };
                                cells(
                                    widgets::strong(t, title.clone()).truncate(),
                                    quiet(fmt::or_dash(s.started_at.as_deref(), fmt::short_date)),
                                    row()
                                        .gap(6.0)
                                        .center_y()
                                        .child(
                                            el().size(7.0, 7.0)
                                                .radius(3.5)
                                                .fill(models::color(t.dark, model)),
                                        )
                                        .child(quiet(model.into()).grow(1.0).w(0.0)),
                                    quiet(agent.clone()),
                                    quiet(cost),
                                )
                                .role("button")
                                .label(title)
                                .focusable(true)
                                .h(38.0)
                                .radius(9.0)
                                .hover(t.text.alpha(0.05))
                                .on_press(move |app: &mut App| app.go(Route::Session(id.clone())))
                            },
                        )
                    },
                );
            col()
                .key("project sessions")
                .w_full()
                .h_full()
                .scroll(ScrollSpec::default())
                .child(items)
                .scroll_bar(&t.kit)
        }
    };
    let more = answer.data.as_ref().is_some_and(|d| d.len() > PAGE);
    let mut c = col()
        .w_full()
        .h_full()
        .min_h(0.0)
        .px(28.0)
        .pt(16.0)
        .gap(8.0)
        .child(head)
        .child(names)
        .child(col().w_full().grow(1.0).min_h(0.0).child(list));
    if more || offset > 0 {
        let step = |key: &str, label: &str, on: bool, to: usize| {
            widgets::button(t, key, label, Look::Quiet, move |app, _| {
                let s = &mut work(app).sessions;
                s.project = Some(id);
                s.offset = to;
            })
            .disabled(!on)
            .opacity(if on { 1.0 } else { 0.4 })
        };
        c = c.child(
            row()
                .w_full()
                .h(44.0)
                .center_y()
                .justify_between()
                .child(step(
                    "before",
                    "Previous",
                    offset > 0,
                    offset.saturating_sub(PAGE),
                ))
                .child(
                    text(format!("{}–{}", offset + 1, offset + count))
                        .font(digits(size::SMALL))
                        .color(t.muted),
                )
                .child(step("after", "Next", more, offset + PAGE)),
        );
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_project_starts_at_its_first_page() {
        let s = Sessions {
            project: Some(1),
            offset: 100,
            sort: "cost".into(),
            ..Sessions::default()
        };
        assert_eq!(
            path(&s, 1),
            "/api/sessions?project_id=1&limit=101&offset=100&sort=cost"
        );
        assert_eq!(
            path(&s, 2),
            "/api/sessions?project_id=2&limit=101&sort=cost"
        );
    }
}
