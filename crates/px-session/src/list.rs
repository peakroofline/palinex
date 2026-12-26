//! The list of sessions beside the transcript.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;

use px_ui::data::Status;
use px_ui::theme::{digits, size};
use px_ui::widgets::{self, Look};
use px_ui::{App, Route, Theme, api, float, fmt, icons, models};
use rune::{El, GrowthSpec, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, memo, row, text};
use rune_kit::{ScrollBar, TextInput};

use crate::events::Session;
use crate::state::State;

const PAGE: usize = 50;
const SORTS: [(&str, &str); 4] = [
    ("", "Newest"),
    ("cost", "Highest cost"),
    ("tokens", "Most tokens"),
    ("errors", "Most errors"),
];

#[derive(Default)]
pub struct List {
    text: TextEdit,
    from: TextEdit,
    to: TextEdit,
    /// The fields after a pause.
    asked: [String; 3],
    run: u64,
    source: String,
    sort: String,
    offset: usize,
    menu: Option<&'static str>,
    filters_open: bool,
    open: HashSet<String>,
}

fn list(app: &mut App) -> &mut List {
    &mut app.slot_mut::<State>().list
}

/// A whole date, or nothing.
fn date(words: &str) -> Option<String> {
    chrono::NaiveDate::parse_from_str(words.trim(), "%Y-%m-%d")
        .ok()
        .map(|d| d.to_string())
}

impl List {
    /// A search or a sort looks at every session by itself.
    fn nested(&self) -> bool {
        self.asked[0].is_empty() && self.sort.is_empty()
    }

    fn path(&self) -> String {
        let some = |s: &str| (!s.is_empty()).then(|| s.to_string());
        "/api/sessions?".to_string()
            + &api::params(&[
                // One more than shows, to know whether there is a next page.
                ("limit", Some((PAGE + 1).to_string())),
                ("offset", Some(self.offset.to_string())),
                ("source", some(&self.source)),
                ("q", some(&self.asked[0])),
                ("from", date(&self.asked[1])),
                ("to", date(&self.asked[2])),
                ("sort", some(&self.sort)),
                ("nest", self.nested().then(|| "1".into())),
            ])
    }
}

fn typed(app: &mut App, _: &mut Tx) {
    let l = list(app);
    l.run += 1;
    let run = l.run;
    app.api.later(Duration::from_millis(300), move |app, _| {
        let l = list(app);
        if l.run != run {
            return;
        }
        let now = [&l.text, &l.from, &l.to].map(|e| e.text.trim().to_string());
        if now != l.asked {
            l.asked = now;
            l.offset = 0;
        }
    });
}

struct Row {
    s: Session,
    depth: usize,
}

fn children_path(id: &str) -> String {
    format!("/api/sessions?limit=200&parent={}", api::encode(id))
}

fn rows(app: &App, l: &List, sessions: &[Session]) -> Vec<Row> {
    fn add(app: &App, l: &List, s: &Session, depth: usize, out: &mut Vec<Row>) {
        out.push(Row {
            s: s.clone(),
            depth,
        });
        if depth < 8
            && l.open.contains(&s.id)
            && let Some(children) = app.query::<Vec<Session>>(&children_path(&s.id)).data
        {
            for child in children.iter() {
                add(app, l, child, depth + 1, out);
            }
        }
    }
    let mut out = Vec::new();
    for s in sessions.iter().take(PAGE) {
        add(app, l, s, 0, &mut out);
    }
    out
}

pub fn view(app: &App, t: &Rc<Theme>, picked: &str, layer: &mut Vec<El>) -> El {
    let first = List::default();
    let l = app.slot::<State>().map_or(&first, |s| &s.list);
    let status = app.query::<Status>("/api/status").data.unwrap_or_default();
    let path = l.path();
    let answer = app.query::<Vec<Session>>(&path);
    let count = answer.data.as_ref().map_or(0, |d| d.len().min(PAGE));

    let mut sources = vec![(String::new(), "All sources".to_string())];
    sources.extend(
        status
            .sources
            .iter()
            .map(|s| (s.name.clone(), status.label(&s.name).to_string())),
    );
    let sorts: Vec<_> = SORTS
        .iter()
        .map(|(id, label)| (id.to_string(), label.to_string()))
        .collect();
    let mut choice = |key: &'static str,
                      label: &str,
                      options: &[(String, String)],
                      now: &str,
                      pick: fn(&mut List, &str)| {
        float::select(
            t,
            key,
            label,
            options,
            now,
            l.menu == Some(key),
            move |app, open| list(app).menu = open.then_some(key),
            move |app, id, _| {
                let l = list(app);
                pick(l, id);
                l.offset = 0;
            },
            layer,
        )
    };
    let source = choice("source", "Source", &sources, &l.source, |l, v| {
        l.source = v.into()
    });
    let sort = choice("sort", "Sort sessions", &sorts, &l.sort, |l, v| {
        l.sort = v.into()
    });
    let field = |edit: &TextEdit, hint: &str, name: &str, lens: fn(&mut List) -> &mut TextEdit| {
        TextInput::new(edit)
            .placeholder(hint)
            .label(name)
            .width(None)
            .on_edit(move |app: &mut App| lens(list(app)))
            .on_change(typed)
            .build(&t.kit)
    };
    let half = |e: El| col().grow(1.0).w(0.0).child(e);
    let bad = |e: &TextEdit| !e.text.trim().is_empty() && date(&e.text).is_none();
    let head = col().w_full().gap(8.0).px(14.0).pb(12.0).child(
        row()
            .w_full()
            .center_y()
            .child(widgets::heading(t, "Sessions").grow(1.0))
            .child(
                text(format!("{count} shown"))
                    .font(digits(size::SMALL))
                    .color(t.muted),
            ),
    );
    let search = field(
        &l.text,
        "Title, project or model",
        "Filter sessions by title, project or model",
        |l| &mut l.text,
    );
    let mut fields = col()
        .w_full()
        .gap(8.0)
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(half(source.w_full().min_w(0.0)))
                .child(half(sort.w_full().min_w(0.0))),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(half(field(
                    &l.from,
                    "From 2026-01-31",
                    "Session start date from",
                    |l| &mut l.from,
                )))
                .child(half(field(
                    &l.to,
                    "To 2026-01-31",
                    "Session start date to",
                    |l| &mut l.to,
                ))),
        );
    if bad(&l.from) || bad(&l.to) {
        fields = fields.child(
            text("Write dates as 2026-01-31.")
                .font(size::CAPTION)
                .color(t.warn),
        );
    }
    let chips = chips(t, l, &status);
    let toggle = widgets::filters_button(t, l.filters_open, chips.len(), |app, _| {
        let l = list(app);
        l.filters_open = !l.filters_open;
        l.menu = None;
    });
    let head = head.child(
        col()
            .w_full()
            .child(
                row()
                    .w_full()
                    .gap(8.0)
                    .center_y()
                    .child(half(search))
                    .child(toggle),
            )
            .child(widgets::filters(l.filters_open, fields, chips)),
    );

    let body = match (&answer.data, &answer.error) {
        (None, Some(error)) => {
            col()
                .w_full()
                .px(14.0)
                .child(widgets::failed(t, error, path.clone()))
        }
        (None, None) => col()
            .w_full()
            .px(18.0)
            .gap(24.0)
            .pt(10.0)
            .children((0..8).map(|n| {
                col()
                    .gap(8.0)
                    .child(widgets::skeleton(t, 220.0 - 18.0 * (n % 3) as f32, 13.0))
                    .child(widgets::skeleton(t, 170.0, 11.0))
            })),
        (Some(d), _) if d.is_empty() => widgets::empty(
            t,
            "No sessions match these filters.",
            "Change or clear a filter.",
            None,
        )
        .px(14.0),
        (Some(d), _) => {
            let rows = Rc::new(rows(app, l, d));
            let (keys, all) = (rows.clone(), rows.clone());
            let (theme, picked, nested) = (t.clone(), picked.to_string(), l.nested());
            let labels: HashMap<String, String> = status
                .sources
                .iter()
                .map(|s| (s.name.clone(), status.label(&s.name).to_string()))
                .collect();
            let open = l.open.clone();
            let current = rows.iter().position(|r| r.s.id == picked);
            let items = col()
                .key("items")
                .w_full()
                .px(8.0)
                .growth(GrowthSpec::default())
                .virtual_rows(
                    rows.len(),
                    62.0,
                    move |_: &App, i| std::borrow::Cow::Owned(keys[i].s.id.clone()),
                    move |_: &App, i| {
                        let r = &all[i];
                        let on = r.s.id == picked;
                        let is_open = open.contains(&r.s.id);
                        let label = labels
                            .get(&r.s.source_name)
                            .map_or(r.s.source_name.as_str(), |l| l);
                        let version = (
                            on,
                            is_open,
                            nested,
                            theme.dark,
                            r.depth,
                            (&r.s.title, &r.s.started_at, r.s.child_count),
                            (r.s.estimated_cost_usd.to_bits(), &r.s.primary_model, label),
                        );
                        memo(&r.s.id, version, || {
                            line(&theme, r, on, is_open, nested, label)
                        })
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
                    let next = current
                        .map_or(0, |c| c.saturating_add_signed(step))
                        .min(rows.len() - 1);
                    let id = rows[next].s.id.clone();
                    tx.scroll_into_view_in("list", id.clone());
                    app.go(Route::Session(id));
                    true
                })
                .child(items)
                .scroll_bar(&t.kit)
        }
    };
    let more = answer.data.as_ref().is_some_and(|d| d.len() > PAGE);
    let range = if count == 0 {
        "0".to_string()
    } else {
        format!("{}–{}", l.offset + 1, l.offset + count)
    };
    let step = |key: &str, label: &str, on: bool, forward: bool| {
        let b = widgets::button(t, key, label, Look::Quiet, move |app, _| {
            let l = list(app);
            l.offset = if forward {
                l.offset + PAGE
            } else {
                l.offset.saturating_sub(PAGE)
            };
        });
        b.disabled(!on).opacity(if on { 1.0 } else { 0.4 })
    };
    col()
        .key("sessions")
        .w(310.0)
        .h_full()
        .min_h(0.0)
        .pt(68.0)
        .border_sides([0.0, 1.0, 0.0, 0.0], t.border)
        .child(head)
        .child(col().w_full().grow(1.0).min_h(0.0).child(body))
        .child(
            row()
                .w_full()
                .h(44.0)
                .px(8.0)
                .center_y()
                .child(step("before", "Previous", l.offset > 0, false))
                .child(el().grow(1.0))
                .child(text(range).font(digits(size::SMALL)).color(t.muted))
                .child(el().grow(1.0))
                .child(step("after", "Next", more, true)),
        )
}

/// One chip for each choice that is on, besides the words.
fn chips(t: &Theme, l: &List, status: &Status) -> Vec<El> {
    let mut on = Vec::new();
    let mut chip = |key: &str, label: String, clear: fn(&mut List)| {
        on.push(widgets::filter_chip(t, key, &label, move |app, _| {
            let l = list(app);
            clear(l);
            l.offset = 0;
        }))
    };
    if !l.source.is_empty() {
        chip("source", status.label(&l.source).to_string(), |l| {
            l.source.clear()
        });
    }
    if let Some((_, label)) = SORTS.iter().find(|s| !s.0.is_empty() && s.0 == l.sort) {
        chip("sort", label.to_string(), |l| l.sort.clear());
    }
    if let Some(from) = date(&l.asked[1]) {
        chip("from", format!("From {from}"), |l| {
            l.from = TextEdit::default();
            l.asked[1].clear();
        });
    }
    if let Some(to) = date(&l.asked[2]) {
        chip("to", format!("To {to}"), |l| {
            l.to = TextEdit::default();
            l.asked[2].clear();
        });
    }
    on
}

fn line(t: &Theme, r: &Row, on: bool, open: bool, nested: bool, source: &str) -> El {
    let s = &r.s;
    let id = s.id.clone();
    let quiet = |words: String| text(words).font(size::SMALL).color(t.muted).truncate();
    let model = s.primary_model.as_deref().unwrap_or("unknown");
    let project = s.project_name.as_deref().unwrap_or("No project");
    let agent = if s.parent_kind.as_deref() == Some("subagent") && r.depth == 0 {
        "subagent · "
    } else {
        ""
    };
    let when = fmt::or_dash(s.started_at.as_deref(), fmt::short_date);
    let button = col()
        .key("open")
        .role("button")
        .label(s.heading())
        .focusable(true)
        .w_full()
        .gap(3.0)
        .px(9.0)
        .py(8.0)
        .radius(10.0)
        .fill(if on {
            t.selected
        } else {
            rune::Color::TRANSPARENT
        })
        .hover(t.text.alpha(0.05))
        .on_press(move |app: &mut App| app.go(Route::Session(id.clone())))
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(
                    text(s.heading())
                        .font(size::STRONG)
                        .color(t.text)
                        .truncate()
                        .grow(1.0)
                        .w(0.0),
                )
                .child(
                    text(s.cost())
                        .font(digits(size::SMALL))
                        .color(t.text_2)
                        .help(s.cost_help()),
                ),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .child(quiet(format!("{agent}{project} · {when}")).grow(1.0).w(0.0)),
        )
        .child(
            row()
                .w_full()
                .gap(6.0)
                .center_y()
                .child(
                    el().size(7.0, 7.0)
                        .radius(3.5)
                        .fill(models::color(t.dark, model)),
                )
                .child(quiet(model.into()).grow(1.0).w(0.0))
                .child(text(source.to_string()).font(size::CAPTION).color(t.muted)),
        );
    let mut c = col()
        .w_full()
        .pb(2.0)
        .pl(r.depth as f32 * 14.0)
        .child(button);
    if s.child_count > 0 && nested {
        let id = s.id.clone();
        let chevron = icons::icon(
            if open {
                &icons::CHEVRON_DOWN
            } else {
                &icons::CHEVRON_RIGHT
            },
            13.0,
            t.muted,
        );
        c = c.child(
            row().child(
                row()
                    .key("children")
                    .role("button")
                    .label(s.children_label())
                    .focusable(true)
                    .expanded(open)
                    .center_y()
                    .gap(4.0)
                    .h(24.0)
                    .px(6.0)
                    .radius(7.0)
                    .hover(t.text.alpha(0.06))
                    .on_press(move |app: &mut App| {
                        let l = list(app);
                        if !l.open.remove(&id) {
                            l.open.insert(id.clone());
                        }
                    })
                    .child(chevron)
                    .child(text(s.children_label()).font(size::SMALL).color(t.muted)),
            ),
        );
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_holds_only_what_is_set() {
        let mut l = List::default();
        assert_eq!(l.path(), "/api/sessions?limit=51&offset=0&nest=1");
        l.asked = ["a b".into(), "2026-1".into(), "2026-02-03".into()];
        assert_eq!(
            l.path(),
            "/api/sessions?limit=51&offset=0&q=a%20b&to=2026-02-03"
        );
    }
}
