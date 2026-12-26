//! The page. `model.rs` has every number and word; this file only draws them.

use std::cell::RefCell;
use std::hash::Hash;
use std::rc::Rc;

use px_ui::chart::{Data, Series, Usage as Chart, spark};
use px_ui::route::CompareTab;
use px_ui::theme::{digits, size};
use px_ui::widgets::{self, Look as Button, Screen};
use px_ui::{App, Route, Theme, icons, logos, models, motion};
use rune::{Color, Cx, El, Span, TextStyle, Tx, col, el, row, text};

use crate::model::{
    CLOSED, Card, Choice, Compared, Eras, Facts, FocusBar, Group, Id, Measured, ModelRow, OPEN,
    OTHER, Of, Output, Page, Piece, Range, Share, Side, Strip, UNKNOWN, Usage, Who,
};
use crate::words::{brief, number, tokens};
use crate::{flow, picker};

const PATH: &str = "/api/trends/facts";
const VS: &str = "trends-vs";

#[derive(Default)]
pub struct TrendsState {
    pub by: Group,
    pub of: Of,
    pub measure: Measured,
    /// Only this agent, model or kind of model.
    pub show: Option<(Group, String)>,
    /// A day in the month of the open calendar.
    pub picker: Option<i64>,
    pub numbers: bool,
    pub counted: bool,
}

fn state(app: &mut App) -> &mut TrendsState {
    app.slot_mut()
}

/// Compare with another period. It is kept between starts.
pub fn set_vs(app: &mut App, vs: &str) {
    state(app).picker = None;
    app.set_prefs(|p| {
        p.other.insert(VS.into(), vs.into());
    });
}

fn toggle(app: &mut App, show: &(Group, String)) {
    let s = state(app);
    s.show = if s.show.as_ref() == Some(show) {
        None
    } else {
        Some(show.clone())
    };
}

fn clock(at: i64) -> String {
    chrono::DateTime::from_timestamp(at, 0).map_or_else(String::new, |d| {
        d.with_timezone(&chrono::Local).format("%H:%M").to_string()
    })
}

/// The page for these inputs. It is computed again only when one changes.
fn computed(facts: &Rc<Facts>, range: Range, choice: Choice) -> (u64, Rc<Page>) {
    struct Last {
        facts: Rc<Facts>,
        range: Range,
        choice: Choice,
        number: u64,
        page: Rc<Page>,
    }
    thread_local! { static LAST: RefCell<Option<Last>> = const { RefCell::new(None) }; }
    LAST.with_borrow_mut(|last| {
        if let Some(l) = last
            && Rc::ptr_eq(&l.facts, facts)
            && l.range == range
            && l.choice == choice
        {
            return (l.number, l.page.clone());
        }
        let number = last.as_ref().map_or(0, |l| l.number) + 1;
        let page = Rc::new(crate::model::page(facts, &range, &choice, clock));
        *last = Some(Last {
            facts: facts.clone(),
            range,
            choice,
            number,
            page: page.clone(),
        });
        (number, page)
    })
}

// ---- parts ----

/// Names and colours of agents and models.
#[derive(Clone)]
pub struct Look(Rc<Facts>);

impl Look {
    pub fn id(&self, id: Id) -> &str {
        self.0.name(id)
    }
    pub fn openness(&self, model: Id) -> Color {
        kind(self.0.weight(model))
    }
    pub fn color(&self, t: &Theme, group: Group, id: Id) -> Color {
        match group {
            _ if id == OTHER => t.text.alpha(0.22),
            Group::Agent => t.agent(self.id(id)),
            Group::Model => models::color(t.dark, self.id(id)),
            Group::Weights => kind(id),
        }
    }
    pub fn logo(&self, t: &Theme, group: Group, id: Id, side: f32) -> El {
        let name = self.0.label(group, id);
        match group {
            Group::Agent => logos::agent(t, self.id(id), &name, side),
            Group::Model => logos::model(t, self.id(id), &name, side),
            Group::Weights => dot(kind(id)),
        }
    }
    fn show(&self, group: Group, id: Id) -> (Group, String) {
        (group, self.id(id).into())
    }
}

fn kind(weight: Id) -> Color {
    logos::openness(match weight {
        CLOSED => Some(false),
        OPEN => Some(true),
        UNKNOWN.. => None,
    })
}

pub fn dot(color: Color) -> El {
    px_ui::chart::dot(color)
}

pub fn button_like(
    look: El,
    key: String,
    label: &str,
    press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    look.key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .on_press(press)
}

/// A name, underlined in its colour.
pub fn named(t: &Theme, name: &str, color: Color, font: TextStyle) -> El {
    text(name.to_string())
        .font(font)
        .color(t.text)
        .spans(vec![Span::new(0, name.len()).underline(color)])
}

fn note(t: &Theme, s: impl Into<String>) -> El {
    widgets::muted(t, s.into())
}

fn kept(t: &Theme, key: &'static str, version: impl Hash, build: impl FnOnce() -> El) -> El {
    rune::memo(key, (t.dark, t.glass, version), build)
}

/// A card with a title. What stands at its right goes below when it is narrow.
fn section(t: &Theme, title: &str, side: Option<El>) -> El {
    widgets::card(t).child(
        row()
            .w_full()
            .flex_wrap()
            .gaps(8.0, 12.0)
            .center_y()
            .justify_between()
            .child(widgets::heading(t, title.to_string()))
            .children(side),
    )
}

fn nothing(t: &Theme, words: impl Into<String>) -> El {
    row()
        .w_full()
        .padding(14.0)
        .radius(10.0)
        .border(1.0, t.border)
        .child(note(t, words).wrap())
}

/// A line that opens something below it.
fn more(
    t: &Theme,
    key: &str,
    label: &str,
    open: bool,
    press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    let arrow = icons::icon(
        if open {
            &icons::CHEVRON_DOWN
        } else {
            &icons::CHEVRON_RIGHT
        },
        14.0,
        t.muted,
    );
    let look = row()
        .h(28.0)
        .px(6.0)
        .gap(5.0)
        .center_y()
        .radius(7.0)
        .hover(t.hover)
        .child(arrow)
        .child(note(t, label));
    button_like(look, key.into(), label, press).expanded(open)
}

// ---- the page ----

pub fn view(app: &App, cx: &mut Cx<App>) -> Screen {
    let t = Theme::of(app, cx);
    let narrow = cx.window_size().0 < 860.0;
    let none = TrendsState::default();
    let s = app.slot::<TrendsState>().unwrap_or(&none);
    let facts = app.query::<Facts>(PATH);
    let bar = |button: Option<El>| {
        row()
            .key("bar")
            .w_full()
            .flex_wrap()
            .gaps(8.0, 14.0)
            .center_y()
            .child(widgets::range_picker(&t, app))
            .child(note(&t, dates(app)))
            .child(el().grow(1.0))
            .children(button)
    };
    let failed = facts.error.as_ref().map(|e| {
        let e = px_ui::ApiError {
            status: e.status,
            message: format!("Could not load Trends: {}", e.message),
        };
        widgets::failed(&t, &e, PATH)
    });
    let Some(facts) = facts.data else {
        let mut parts = vec![bar(None)];
        match failed {
            Some(failed) => parts.push(failed),
            None => parts.extend(loading(&t)),
        }
        return widgets::page(&t, "trends", parts).into();
    };

    let vs = app
        .prefs
        .other
        .get(VS)
        .and_then(|v| v.as_str())
        .unwrap_or("6m")
        .to_string();
    let choice = Choice {
        vs: vs.clone(),
        by: s.by,
        of: s.of,
        measure: s.measure,
        show: s.show.clone(),
    };
    let range = Range {
        kind: app.prefs.range.clone(),
        custom: app.prefs.custom_range.clone(),
    };
    let (number, p) = computed(&facts, range, choice);
    let look = Look(facts.clone());
    let version = (number, narrow);

    let mut parts = vec![bar(Some(picker::button(
        &t,
        &p.periods,
        &vs,
        s.picker.is_some(),
        narrow,
    )))];
    parts.extend(failed);
    let units = widgets::segmented(
        &t,
        "measure",
        &["Tokens", "Requests"],
        s.measure as usize,
        |app, i, _| state(app).measure = [Measured::Tokens, Measured::Requests][i],
    );
    parts.push(
        row()
            .key("lead")
            .w_full()
            .items_start()
            .gap(16.0)
            .child(lead(&t, &look, &p.lead))
            .child(units),
    );
    if facts.is_empty() {
        parts.push(widgets::card(&t).child(widgets::empty(
            &t,
            "No history yet",
            "Trends fills when Palinex has read sessions of your agents.",
            None,
        )));
    } else {
        parts.push(kept(&t, "cards", version, || cards(&t, &look, &p)));
        parts.extend(p.bar.as_ref().map(|b| focus_bar(&t, &look, b)));
        parts.extend(
            p.eras
                .as_ref()
                .map(|e| kept(&t, "eras", version, || eras(&t, &look, &p, e))),
        );
        parts.push(kept(&t, "usage", (version, s.numbers), || {
            usage(&t, &look, &p, s.by, s.measure, s.numbers)
        }));
        if !matches!(p.compared, Compared::Off) {
            parts.push(kept(&t, "compared", version, || {
                compared(&t, &look, &p, narrow)
            }));
        }
        parts.push(kept(&t, "flows", version, || flows(&t, &look, &p, s.of)));
        parts.push(kept(&t, "output", version, || output(&t, &p.output)));
        parts.push(kept(&t, "models", version, || by_model(&t, &look, &p)));
        parts.push(counted(&t, p.missing_folders, s.counted));
    }
    let layer = s
        .picker
        .map(|day| picker::panel(&t, &facts, &p.periods, &vs, day, narrow))
        .into_iter()
        .collect();
    Screen {
        body: widgets::page(&t, "trends", parts),
        layer,
    }
}

/// What the period covers, as below the period picker of the dashboard.
fn dates(app: &App) -> String {
    let today = chrono::Utc::now().date_naive();
    let since = |days: u64| {
        format!(
            "{} → {today} · UTC calendar days",
            today - chrono::Days::new(days)
        )
    };
    match (&*app.prefs.range, &app.prefs.custom_range) {
        ("24h", _) => "Rolling last 24 hours · exact timestamps".into(),
        ("7d", _) => since(6),
        ("30d", _) => since(29),
        ("90d", _) => since(89),
        ("365d", _) => since(364),
        ("custom", Some((a, b))) => format!("{} → {} · UTC calendar days", a.min(b), a.max(b)),
        _ => "All recorded dates · UTC calendar days".into(),
    }
}

fn loading(t: &Theme) -> Vec<El> {
    vec![
        note(
            t,
            "Reading your history. The first time after an update takes a few seconds.",
        ),
        el().w_full()
            .gaps(12.0, 12.0)
            .auto_fit_columns(290.0)
            .children((0..3).map(|_| widgets::card_loading(t, 196.0))),
        widgets::card_loading(t, 150.0),
        widgets::card_loading(t, 560.0),
    ]
}

fn lead(t: &Theme, look: &Look, pieces: &[Piece]) -> El {
    let (mut words, mut spans) = (String::new(), Vec::new());
    for piece in pieces {
        let start = words.len();
        match piece {
            Piece::Text(s) => words += s,
            Piece::Name(group, id, name) => {
                words += name;
                spans.push(Span::new(start, words.len()).underline(look.color(t, *group, *id)));
            }
        }
    }
    text(words)
        .font(size::TITLE)
        .color(t.text)
        .spans(spans)
        .wrap()
        .grow(1.0)
        .w(0.0)
        .role("heading")
}

fn cards(t: &Theme, look: &Look, p: &Page) -> El {
    // Light in the colours of the main agents.
    let glow = p.glow.first().map(|first| {
        let light = |at: [f32; 2], id: Id, alpha: f32| {
            let color = t.agent(look.id(id));
            let stops = [0.0, 0.25, 0.5, 0.75, 1.0]
                .map(|at: f32| (at, color.alpha(alpha * (1.0 - at * at * (3.0 - 2.0 * at)))));
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .radial_gradient(at, [270.0, 205.0], stops)
        };
        let strength = if t.dark { 0.20 } else { 0.11 };
        el().key("glow")
            .pin(Some(-28.0), Some(-110.0), Some(-28.0), None)
            .h(420.0)
            .inert()
            .a11y_hidden()
            .child(light([0.24, 0.5], *first, strength))
            .child(light(
                [0.76, 0.5],
                p.glow[p.glow.len() - 1],
                strength * 0.85,
            ))
    });
    let card = |(title, card): (&'static str, &Option<Card>)| {
        let frame = widgets::card(t)
            .padding(16.0)
            .gap(8.0)
            .min_h(196.0)
            .fill(t.surface.alpha(if t.dark { 0.72 } else { 0.8 }))
            .child(note(t, title));
        let Some(c) = card else {
            return frame.key(title).child(note(t, "None in this period."));
        };
        let (color, show) = (look.color(t, c.group, c.id), look.show(c.group, c.id));
        let on = p.focus.is_some_and(|f| f.group == c.group && f.id == c.id);
        let about = col()
            .grow(1.0)
            .w(0.0)
            .gap(5.0)
            .child(named(t, &c.name, color, size::TITLE).truncate())
            .child(note(t, c.note.clone()).wrap());
        let look = frame
            .hover_border(color)
            .border(1.0, if on { color } else { t.border_strong })
            .child(
                row()
                    .w_full()
                    .items_start()
                    .gap(14.0)
                    .child(look.logo(t, c.group, c.id, 40.0))
                    .child(about),
            )
            .child(el().grow(1.0))
            .child(spark(t, &format!("spark {title}"), &c.bars, color, 34.0))
            .child(note(t, p.cards_foot));
        button_like(
            look,
            title.into(),
            &format!("{title}: {}. {}", c.name, c.note),
            move |app, _| toggle(app, &show),
        )
        .a11y_selected(on)
    };
    let list = ["Top agent", "Top closed model", "Top open model"]
        .into_iter()
        .zip(&p.cards)
        .map(card);
    el().w_full().children(glow).child(
        el().w_full()
            .gaps(12.0, 12.0)
            .auto_fit_columns(290.0)
            .children(list),
    )
}

fn focus_bar(t: &Theme, look: &Look, b: &FocusBar) -> El {
    let (group, id, work) = (b.focus.group, b.focus.id, b.work.clone());
    let color = look.color(t, group, id);
    row()
        .key("focus")
        .w_full()
        .flex_wrap()
        .gaps(6.0, 18.0)
        .center_y()
        .px(14.0)
        .py(10.0)
        .radius(12.0)
        .fill(t.surface)
        .border(1.0, color)
        .transition(motion::row())
        .child(
            row()
                .gap(8.0)
                .center_y()
                .child(look.logo(t, group, id, 18.0))
                .child(named(t, &b.name, color, size::STRONG)),
        )
        .children(
            b.parts
                .iter()
                .map(|p| text(p.clone()).font(size::BODY).color(t.text)),
        )
        .child(note(t, b.used.clone()))
        .child(el().grow(1.0))
        .child(
            row()
                .gap(8.0)
                .child(widgets::button(
                    t,
                    "focus work",
                    "Open in Work",
                    Button::Plain,
                    move |app, _| app.go_work(work.clone()),
                ))
                .child(widgets::button(
                    t,
                    "focus all",
                    "Show all",
                    Button::Plain,
                    |app, _| state(app).show = None,
                )),
        )
}

fn eras(t: &Theme, look: &Look, p: &Page, e: &Eras) -> El {
    let block = |(i, run): (usize, &crate::model::Run)| {
        let place = col().grow(run.months as f32).w(0.0).h(58.0).radius(7.0);
        let Some(id) = run.model else {
            return place.key(format!("era {i}")).fill(t.text.alpha(0.04));
        };
        let (color, show) = (look.color(t, Group::Model, id), look.show(Group::Model, id));
        let look = place
            .fill(color.alpha(0.30))
            .hover_fill(color.alpha(0.44))
            .px(7.0)
            .justify_center()
            .items_start()
            .gap(4.0)
            .clip_x()
            .child(look.logo(t, Group::Model, id, 18.0))
            .child(
                text(run.short.clone())
                    .font(size::CAPTION)
                    .color(t.text)
                    .w_full()
                    .truncate(),
            );
        button_like(
            look,
            format!("era {i}"),
            &format!("{}, {}", run.name, run.when),
            move |app, _| toggle(app, &show),
        )
        .help(run.name.clone())
        .help_row(run.when.clone())
    };
    let behind = |(i, m): (usize, &crate::model::Month)| {
        let place = row()
            .key(format!("behind {i}"))
            .grow(1.0)
            .w(0.0)
            .h(26.0)
            .center()
            .gap(4.0)
            .children(
                m.top
                    .iter()
                    .skip(1)
                    .map(|x| look.logo(t, Group::Model, x.0, 14.0)),
            );
        m.top
            .iter()
            .fold(place.help(m.name.clone()), |e, (_, name, share)| {
                e.help_row(format!("{name}  {share}"))
            })
    };
    let ends =
        |m: Option<&crate::model::Month>| note(t, m.map_or(String::new(), |m| m.name.clone()));
    let table = col()
        .grow(1.0)
        .min_w((e.months.len() as f32 * 40.0).max(640.0))
        .gap(3.0)
        .child(
            row()
                .w_full()
                .gap(2.0)
                .children(e.runs.iter().enumerate().map(block)),
        )
        .child(
            row()
                .w_full()
                .gap(2.0)
                .children(e.months.iter().enumerate().map(behind)),
        )
        .child(
            row()
                .w_full()
                .justify_between()
                .child(ends(e.months.first()))
                .child(ends(e.months.last())),
        );
    section(
        t,
        "Your main model, month by month",
        Some(note(t, format!("by {}, with the next two below", p.unit))),
    )
    .child(row().w_full().scroll_x().child(table))
}

fn usage(t: &Theme, look: &Look, p: &Page, by: Group, measure: Measured, numbers: bool) -> El {
    let u: &Usage = &p.usage;
    let amount: fn(f32) -> String = match measure {
        Measured::Tokens => |v| tokens(v.into()),
        Measured::Requests => |v| number(v.into()),
    };
    let data = |series: Vec<Series>, format: fn(f32) -> String| Data {
        labels: u.labels.clone(),
        series,
        format: Rc::new(format),
    };
    let one = |bars: &[f32], format| {
        data(
            vec![Series {
                name: String::new(),
                color: t.chart[0],
                values: bars.to_vec(),
            }],
            format,
        )
    };
    let strip = |title: &str, s: &Strip, data: &Data, height: f32, last: bool| {
        let chart = Chart::new(title, data)
            .label(title)
            .heads(&u.heads)
            .gutter(52.0)
            .widest(46.0)
            .peak()
            .height(height + if last { 34.0 } else { 9.0 });
        let words = col().w(156.0).gap(1.0).child(note(t, title)).child(
            text(s.value.clone())
                .font(digits(size::TITLE))
                .color(t.text),
        );
        let words = if s.note.is_empty() {
            words
        } else {
            words.child(note(t, s.note.clone()).wrap())
        };
        col().w_full().gap(10.0).child(widgets::divider(t)).child(
            row()
                .w_full()
                .flex_wrap()
                .gaps(6.0, 14.0)
                .center_y()
                .child(words)
                .child(
                    col()
                        .grow(1.0)
                        .flex_basis(440.0)
                        .min_w(0.0)
                        .child(if last { chart } else { chart.without_labels() }.build(t)),
                ),
        )
    };
    let sizes = data(
        u.series
            .iter()
            .map(|(id, name, bars)| Series {
                name: name.clone(),
                color: look.color(t, u.group, *id),
                values: bars.clone(),
            })
            .collect(),
        amount,
    );
    let time: fn(f32) -> String = |v| brief(v.into());
    let count: fn(f32) -> String = |v| number(v.into());
    let legend = u.series.iter().map(|(id, name, _)| {
        let mark = row()
            .h(26.0)
            .px(8.0)
            .gap(6.0)
            .center_y()
            .radius(7.0)
            .child(dot(look.color(t, u.group, *id)));
        let label = text(name.clone()).font(size::SMALL).color(t.text_2);
        if *id == OTHER {
            return mark.key("legend rest").child(label);
        }
        let mark = if u.group == Group::Weights {
            mark
        } else {
            mark.child(look.logo(t, u.group, *id, 16.0))
        };
        let show = look.show(u.group, *id);
        button_like(
            mark.child(label).hover(t.hover),
            format!("legend {id}"),
            &format!("Show only {name}"),
            move |app, _| toggle(app, &show),
        )
    });
    let picks = widgets::segmented(
        t,
        "by",
        &["Agents", "Models", "Open or closed"],
        by as usize,
        |app, i, _| {
            let s = state(app);
            (s.by, s.show) = ([Group::Agent, Group::Model, Group::Weights][i], None);
        },
    );
    let mut card = section(t, "How your usage moved", Some(picks)).child(strip(
        if measure == Measured::Tokens {
            "Tokens"
        } else {
            "Requests"
        },
        &u.size,
        &sizes,
        150.0,
        false,
    ));
    if let Some(work) = &u.work {
        card = card.child(strip(
            "Time with an agent at work",
            work,
            &one(&work.bars, time),
            54.0,
            false,
        ));
    }
    card = card
        .child(strip(
            if p.focus.is_some() {
                "Commits linked"
            } else {
                "Commits"
            },
            &u.commits,
            &one(&u.commits.bars, count),
            54.0,
            false,
        ))
        .child(strip(
            "Long runs",
            &u.long,
            &one(&u.long.bars, time),
            54.0,
            true,
        ))
        .child(row().w_full().flex_wrap().gaps(2.0, 4.0).children(legend))
        .child(
            row().child(more(t, "numbers", "See the numbers", numbers, |app, _| {
                let s = state(app);
                s.numbers = !s.numbers;
            })),
        );
    if numbers {
        let heads = [
            "When",
            if measure == Measured::Tokens {
                "Tokens"
            } else {
                "Requests"
            },
            "Time with an agent",
            "Commits",
        ]
        .map(String::from);
        card = card.child(table(
            t,
            480.0,
            &[0.0, 90.0, 130.0, 80.0],
            &heads,
            u.table.iter().map(|r| r.to_vec()).collect(),
        ));
    }
    card
}

/// Rows of plain words. The first column takes the room, the others have a width.
fn table(t: &Theme, least: f32, widths: &[f32], heads: &[String], rows: Vec<Vec<String>>) -> El {
    let line = |words: &[String], head: bool| {
        row()
            .w_full()
            .min_h(if head { 26.0 } else { 32.0 })
            .gap(10.0)
            .center_y()
            .role("row")
            .children(words.iter().zip(widths).map(|(w, width)| {
                let word = text(w.clone())
                    .font(if head {
                        size::CAPTION
                    } else {
                        digits(size::BODY)
                    })
                    .color(if head { t.muted } else { t.text });
                if *width == 0.0 {
                    word.grow(1.0).w(0.0).truncate()
                } else {
                    row().w(*width).justify_end().child(word)
                }
            }))
    };
    row().w_full().scroll_x().child(
        col()
            .grow(1.0)
            .min_w(least)
            .role("table")
            .child(line(heads, true))
            .children(rows.iter().map(|r| {
                col()
                    .w_full()
                    .child(widgets::divider(t))
                    .child(line(r, false))
            })),
    )
}

fn compared(t: &Theme, look: &Look, p: &Page, narrow: bool) -> El {
    let (about, sides, lines, new, gone) = match &p.compared {
        Compared::Off => return el(),
        Compared::Thin(name) => {
            return section(t, "Then and now", None).child(nothing(t, format!("Almost nothing was recorded then ({name}). Pick another time in the calendar at the top.")));
        }
        Compared::Full {
            note,
            sides,
            lines,
            new,
            gone,
        } => (*note, sides, lines, new, gone),
    };
    let side = |s: &Side| {
        let who = |group: Group, list: &[Who]| -> Vec<El> {
            list.iter()
                .map(|w| {
                    row()
                        .w_full()
                        .h(28.0)
                        .gap(10.0)
                        .center_y()
                        .child(look.logo(t, group, w.id, 18.0))
                        .child(named(t, &w.name, look.color(t, group, w.id), size::BODY).truncate())
                        .child(note(t, w.share.clone()))
                })
                .collect()
        };
        let mix = s.mix.iter().map(|(id, words, v)| {
            el().key(format!("mix {id}"))
                .grow(v * 1e3)
                .w(2.0)
                .h(12.0)
                .fill(t.agent(look.id(*id)))
                .help(words.clone())
        });
        let shipped = if s.shipped.is_empty() {
            note(t, "No commits found")
        } else {
            row()
                .w_full()
                .flex_wrap()
                .gaps(4.0, 12.0)
                .children(s.shipped.iter().map(|(name, n)| {
                    row()
                        .gap(5.0)
                        .child(widgets::strong(t, name.clone()))
                        .child(note(t, n.clone()))
                }))
        };
        col()
            .key(s.title.clone())
            .padding(16.0)
            .radius(12.0)
            .fill(t.text.alpha(0.03))
            .border(1.0, t.border)
            .child(widgets::heading(t, s.title.clone()))
            .child(note(t, s.when.clone()))
            .child(
                row()
                    .w_full()
                    .gap(2.0)
                    .radius(4.0)
                    .clip_x()
                    .mt(12.0)
                    .mb(8.0)
                    .children(mix),
            )
            .children(who(Group::Agent, &s.agents))
            .child(note(t, s.open.clone()).wrap().mt(10.0).mb(2.0))
            .children(who(Group::Model, &s.models))
            .child(note(t, "Shipping, by commits").mt(10.0).mb(4.0))
            .child(shipped)
    };
    let word = |w: &str, font: TextStyle, color: Color, width: f32| {
        row()
            .w(width)
            .justify_end()
            .child(text(w.to_string()).font(digits(font)).color(color))
    };
    let bars = |then: f32, now: f32| {
        col()
            .grow(1.0)
            .w(0.0)
            .gap(3.0)
            .child(
                el().h(7.0)
                    .radius(2.0)
                    .w_frac(then)
                    .fill(t.text.alpha(0.22)),
            )
            .child(el().h(7.0).radius(2.0).w_frac(now).fill(t.chart[0]))
    };
    let line = |name: El, cells: [El; 2], pair: Option<El>, last: El| {
        row()
            .w_full()
            .min_h(34.0)
            .gap(12.0)
            .center_y()
            .role("row")
            .child(name)
            .children(cells)
            .children(pair)
            .child(last)
    };
    let name =
        |w: &str, color: Color, font: TextStyle| text(w.to_string()).font(font).color(color).wrap();
    let name = |w: &str, color: Color, font: TextStyle| {
        if narrow {
            name(w, color, font).grow(1.0).w(0.0)
        } else {
            name(w, color, font).w(250.0)
        }
    };
    let head = line(
        name("", t.muted, size::CAPTION),
        ["Then", "Now"].map(|w| word(w, size::CAPTION, t.muted, 70.0)),
        (!narrow).then(|| el().grow(1.0).w(0.0)),
        word("Change", size::CAPTION, t.muted, 76.0),
    );
    let rows = lines.iter().map(|l| {
        col().w_full().child(widgets::divider(t)).child(line(
            name(&l.text, t.text, size::BODY),
            [
                word(&l.then, size::BODY, t.text_2, 70.0),
                word(&l.now, size::STRONG, t.text, 70.0),
            ],
            (!narrow).then(|| bars(l.bars[0], l.bars[1])),
            word(&l.change, size::BODY, t.text, 76.0),
        ))
    });
    let chips = |title: &str, list: &[(Id, String)]| {
        let chip = |(id, name): &(Id, String)| {
            let show = look.show(Group::Model, *id);
            let look = row()
                .h(28.0)
                .pl(7.0)
                .pr(11.0)
                .gap(6.0)
                .center_y()
                .radius(14.0)
                .border(1.0, t.border_strong)
                .hover(t.text.alpha(0.07))
                .child(look.logo(t, Group::Model, *id, 16.0))
                .child(text(name.clone()).font(size::SMALL).color(t.text));
            button_like(
                look,
                format!("{title} {id}"),
                &format!("Show only {name}"),
                move |app, _| toggle(app, &show),
            )
        };
        let list = if list.is_empty() {
            note(t, "None")
        } else {
            row()
                .w_full()
                .flex_wrap()
                .gaps(6.0, 6.0)
                .children(list.iter().map(chip))
        };
        col().gap(7.0).child(note(t, title)).child(list)
    };
    section(t, "Then and now", Some(note(t, about)))
        .child(
            el().w_full()
                .gaps(12.0, 12.0)
                .auto_fit_columns(330.0)
                .children(sides.iter().map(side)),
        )
        .child(col().w_full().role("table").child(head).children(rows))
        .child(
            el().w_full()
                .gaps(14.0, 36.0)
                .auto_fit_columns(330.0)
                .child(chips("New since then", new))
                .child(chips("You stopped using", gone)),
        )
}

fn flows(t: &Rc<Theme>, look: &Look, p: &Rc<Page>, of: Of) -> El {
    let picks = widgets::segmented(
        t,
        "of",
        &["All", "Closed", "Open"],
        of as usize,
        |app, i, _| state(app).of = [Of::All, Of::Closed, Of::Open][i],
    );
    let card = section(t, "Which model runs in which agent", Some(picks));
    match &p.flow {
        Some(f) => card.child(flow::view(t, look, p, f)),
        None => card.child(nothing(
            t,
            format!(
                "No {}models in this period.",
                match of {
                    Of::All => "",
                    Of::Closed => "closed ",
                    Of::Open => "open ",
                }
            ),
        )),
    }
}

fn output(t: &Theme, o: &Output) -> El {
    let lines =
        |list: &[Share], work: bool| -> Vec<El> {
            if list.is_empty() {
                return vec![nothing(t, "Nothing in this period.")];
            }
            list.iter()
                .map(|s| {
                    let look =
                        row()
                            .w_full()
                            .h(28.0)
                            .px(6.0)
                            .gap(10.0)
                            .center_y()
                            .radius(7.0)
                            .child(
                                text(s.name.clone())
                                    .font(size::BODY)
                                    .color(t.text)
                                    .w(140.0)
                                    .truncate(),
                            )
                            .child(
                                el().grow(1.0).w(0.0).child(
                                    el().h(10.0)
                                        .min_w(2.0)
                                        .radius(3.0)
                                        .w_frac(s.part)
                                        .fill(t.chart[0]),
                                ),
                            )
                            .child(row().w(50.0).justify_end().child(
                                text(s.value.clone()).font(digits(size::BODY)).color(t.text),
                            ));
                    if !work {
                        return look;
                    }
                    let q = s.name.clone();
                    button_like(
                        look.hover(t.hover),
                        format!("shipped {q}"),
                        &format!("{q}, {} commits. Open in Work", s.value),
                        move |app, _| {
                            app.go_work(px_ui::WorkFilter {
                                q: q.clone(),
                                ..Default::default()
                            })
                        },
                    )
                })
                .collect()
        };
    el().w_full()
        .gaps(18.0, 18.0)
        .auto_fit_columns(340.0)
        .child(
            section(t, "What you shipped", Some(note(t, "commits by project")))
                .child(col().w_full().children(lines(&o.shipped, true)))
                .children(o.linked.clone().map(|l| note(t, l).wrap())),
        )
        .child(
            section(
                t,
                "What agents changed",
                Some(note(t, "kind of file, by edits")),
            )
            .child(col().w_full().children(lines(&o.changed, false))),
        )
}

fn by_model(t: &Theme, look: &Look, p: &Page) -> El {
    let card = section(
        t,
        "How agents work for you, model by model",
        Some(note(t, "your own requests, oldest model first")),
    );
    if p.models.is_empty() {
        return card.child(nothing(
            t,
            format!(
                "Not enough requests in this period. It needs {} for a model.",
                p.need
            ),
        ));
    }
    let cell = |w: &str, width: f32, head: bool| {
        row().w(width).justify_end().child(
            text(w.to_string())
                .font(if head {
                    size::CAPTION
                } else {
                    digits(size::BODY)
                })
                .color(if head { t.muted } else { t.text })
                .wrap(),
        )
    };
    let line = |name: El, requests: El, time: El, calls: El, failed: El| {
        row()
            .w_full()
            .min_h(38.0)
            .gap(12.0)
            .center_y()
            .role("row")
            .child(name)
            .child(requests)
            .child(time)
            .child(calls)
            .child(failed)
    };
    let head = line(
        text("Agent and model")
            .font(size::CAPTION)
            .color(t.muted)
            .w(230.0),
        cell("Requests", 64.0, true),
        text("Time on one request, typical to long")
            .font(size::CAPTION)
            .color(t.muted)
            .grow(1.0)
            .w(0.0),
        cell("Tool calls per request", 128.0, true),
        cell("Failed calls per 100", 118.0, true),
    );
    let one = |m: &ModelRow| {
        let (agent, work, both) = (m.of_agent.clone(), m.work.clone(), (m.agent, m.model));
        let name = row()
            .w(230.0)
            .gap(4.0)
            .center_y()
            .child(
                button_like(
                    el().size(28.0, 28.0)
                        .center()
                        .radius(7.0)
                        .hover(t.hover)
                        .child(look.logo(t, Group::Agent, m.agent, 18.0)),
                    format!("agent {both:?}"),
                    &format!("Open {} in Work", m.agent_name),
                    move |app, _| app.go_work(agent.clone()),
                )
                .help(format!("Open {} in Work", m.agent_name)),
            )
            .child(button_like(
                row()
                    .shrink()
                    .h(28.0)
                    .px(4.0)
                    .center_y()
                    .radius(7.0)
                    .hover(t.hover)
                    .child(
                        named(t, &m.name, look.color(t, Group::Model, m.model), size::BODY)
                            .truncate(),
                    ),
                format!("model {both:?}"),
                &format!("{} in {}. Open in Work", m.name, m.agent_name),
                move |app, _| app.go_work(work.clone()),
            ));
        let (typical, long, color, ink) = (
            m.typical,
            m.long,
            t.agent(look.id(m.agent)).alpha(0.8),
            t.text,
        );
        let span = el()
            .w_full()
            .h(14.0)
            .shape_with(move |[w, _], _| {
                let at = |v: f32| 4.0 + v * (w - 10.0);
                rune::Shape::new()
                    .rect([at(typical), 4.0, at(long) - at(typical), 6.0], color)
                    .rect([at(typical) - 1.0, 1.0, 2.0, 12.0], ink)
            })
            .a11y_hidden();
        col().w_full().child(widgets::divider(t)).child(line(
            name,
            cell(&m.requests, 64.0, false),
            col()
                .grow(1.0)
                .w(0.0)
                .py(5.0)
                .gap(2.0)
                .child(span)
                .child(note(t, m.time.clone())),
            cell(&m.calls, 128.0, false),
            cell(&m.failed, 118.0, false),
        ))
    };
    let about = "Compare models inside one agent only, because agents record failures in different ways. These are your real requests, not a test: for that, use Compare models.";
    card.child(
        row().w_full().scroll_x().child(
            col()
                .grow(1.0)
                .min_w(820.0)
                .role("table")
                .child(head)
                .children(p.models.iter().map(one)),
        ),
    )
    .child(
        row()
            .w_full()
            .flex_wrap()
            .gaps(8.0, 12.0)
            .center_y()
            .child(note(t, about).wrap().grow(1.0).flex_basis(420.0))
            .child(widgets::button(
                t,
                "compare models",
                "Compare models",
                Button::Plain,
                |app, _| app.go(Route::Compare(CompareTab::Run)),
            )),
    )
}

fn counted(t: &Theme, missing: i64, open: bool) -> El {
    let toggle = row().child(more(t, "counted", "How this is counted", open, |app, _| {
        let s = state(app);
        s.counted = !s.counted;
    }));
    if !open {
        return toggle;
    }
    let gone = format!(
        "{} project folders are gone from this computer, so their commits cannot be read.",
        number(missing as f64)
    );
    let lines = [
        "Tokens include cache. Days are UTC, hours are your local time.",
        "A request is a message that you wrote. Messages that agents add themselves are left out. Its time is the work until your next message.",
        "Time with an agent counts side-by-side agents once, and a break as 2 minutes at most.",
        "Commits are yours only, by the git email of each repository. One is linked to an agent when the agent printed its hash, or ran a commit command within 2 minutes. They update with Rescan.",
        if missing > 0 { &gone } else { "" },
        "Open or closed comes from models.dev. Nexus is a router, and the log does not say which model answered, so it is “not known”.",
        "Some agents do not record tokens for every answer. Requests can show more use than tokens.",
    ];
    col().w_full().gap(8.0).child(toggle).child(
        widgets::card(t)
            .gap(8.0)
            .transition(motion::row())
            .children(lines.into_iter().filter(|l| !l.is_empty()).map(|l| {
                row()
                    .w_full()
                    .items_start()
                    .gap(9.0)
                    .child(el().size(4.0, 4.0).radius(2.0).mt(7.0).fill(t.muted))
                    .child(widgets::body(t, l.to_string()).grow(1.0).w(0.0))
            })),
    )
}
