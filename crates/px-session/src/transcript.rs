//! The rows of the transcript, in one virtual list with measured heights.

use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use px_ui::theme::{digits, size};
use px_ui::{App, Route, Theme, fmt, glass, icons, widgets};
use rune::{
    Align, Color, El, GrowthSpec, Icon, KeyEvent, LineFill, ScrollSpec, Span, TextHighlight,
    TextStyle, Tx, col, el, memo, row, text,
};
use rune_kit::{Markdown, MarkdownStyle, ScrollBar, TextInput};

use crate::events::{Body, Call, Item, Kind, Message, Note};
use crate::state::{self, Mark, Pane, Side, Transcript, get};
use crate::{find, header};

const CODE: TextStyle = TextStyle::new(12.0, 450.0).lh(18.0).mono();
const LINE: TextStyle = TextStyle::new(12.0, 450.0).mono();
static CHEVRON_UP: Icon = Icon::svg(
    "chevron-up",
    r##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="m6 15 6-6 6 6"/></svg>"##,
);
const PROSE: f32 = 720.0;
const COLUMN: f32 = 860.0;

/// The column in the middle that every row of the transcript stands in.
pub fn column(inner: El) -> El {
    col()
        .w_full()
        .px(22.0)
        .items_center()
        .child(inner.w_full().max_w(COLUMN))
}

/// The opened part of a row, with a line that leads from its first line down.
fn opened(t: &Theme) -> El {
    col()
        .w_full()
        .pl(12.0)
        .border_sides([0.0, 0.0, 0.0, 2.0], t.border_strong)
}

pub fn view(app: &App, t: &Rc<Theme>, s: &Transcript) -> El {
    let (count, id) = (s.items.len() + 2, s.id.clone());
    let (keys, sizes, rows, seen, tail) =
        (id.clone(), id.clone(), id.clone(), id.clone(), id.clone());
    let theme = t.clone();
    // Row 0 is the head of the page, the last row is what comes below the events.
    let list = col()
        .key("rows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            count,
            40.0,
            move |app: &App, i| match (i, get(app, &keys)) {
                (0, _) => "head".into(),
                (i, Some(s)) if i <= s.items.len() => s.items[i - 1].key.as_str().into(),
                _ => "foot".into(),
            },
            move |app: &App, i| {
                let Some(s) = get(app, &rows) else {
                    return el();
                };
                if i == 0 {
                    return header::view(app, &theme, s);
                }
                match s.items.get(i - 1) {
                    Some(item) => item_row(&theme, s, item),
                    None => foot(&theme, s),
                }
            },
        )
        .virtual_row_estimates(move |app: &App, i| {
            get(app, &sizes)
                .and_then(|s| s.items.get(i.checked_sub(1)?))
                .map(|i| i.estimate)
        })
        .virtual_row_estimates_version((&id, s.version))
        .virtual_rows_version((&id, s.version))
        .on_visible_rows(move |app: &mut App, range| {
            if let Some(s) = get(app, &seen) {
                s.show_range(range);
            }
            false
        });
    let scroll = col()
        .key("transcript")
        .w_full()
        .h_full()
        .fill(if t.glass { Color::TRANSPARENT } else { t.bg })
        .scroll(ScrollSpec {
            stick_bottom: s.follow,
        })
        .on_scroll_tail_gap_if(24.0, move |app: &mut App, far| {
            let Some(s) = get(app, &tail) else {
                return false;
            };
            let follow = !far && !s.loading_more();
            if s.follow == follow {
                return false;
            }
            if let Some(s) = state::get_mut(app, &tail) {
                s.follow = follow;
            }
            true
        })
        .child(list);
    col()
        .key(format!("detail {id}"))
        .grow(1.0)
        .w(0.0)
        .h_full()
        .min_h(0.0)
        .child(scroll.scroll_bar(&t.kit))
        .child(bar(app, t, s))
}

fn foot(t: &Theme, s: &Transcript) -> El {
    let end = col().w_full().px(22.0).pt(10.0).pb(86.0);
    if s.items.is_empty() {
        return end.child(widgets::empty(
            t,
            "This session has no indexed events.",
            "The log holds no messages or tool calls.",
            None,
        ));
    }
    if s.loading_more() {
        end.child(widgets::muted(t, "Loading more events…"))
    } else {
        end
    }
}

/// Position, search and jumps, on glass over the end of the page.
fn bar(_app: &App, t: &Theme, s: &Transcript) -> El {
    #[allow(clippy::type_complexity)]
    let small =
        |key: &str, icon: &'static Icon, label: &str, press: Box<dyn Fn(&mut App, &mut Tx)>| {
            widgets::icon_button(t, key, icon, label, press).help(label)
        };
    let id = || s.id.clone();
    let searching = !s.find.query.is_empty();
    let (typed, keys, clear, up, down, before, after, end) =
        (id(), id(), id(), id(), id(), id(), id(), id());
    let lens = id();
    let field = TextInput::new(&s.find.edit)
        .placeholder("Find in this session")
        .label("Find in this session")
        .plain()
        .leading_icon(&icons::SEARCH)
        .width(Some(190.0))
        .on_edit_opt(move |app: &mut App| state::get_mut(app, &lens).map(|s| &mut s.find.edit))
        .on_change(move |app: &mut App, _| find::changed(app, &typed))
        .on_key_preview(move |app: &mut App, e: &KeyEvent, tx| {
            match e.key {
                rune::Key::Enter => find::next(app, &keys, !e.mods.shift, tx),
                rune::Key::Escape => find::clear(app, &clear),
                _ => return false,
            }
            true
        })
        .build(&t.kit)
        .key("find");
    let mut parts = row()
        .center_y()
        .gap(2.0)
        .px(6.0)
        .h(44.0)
        .child(
            row()
                .key("range")
                .px(10.0)
                .gap(4.0)
                .child(text("Events").font(size::SMALL).color(t.muted))
                .child(
                    text(s.range.get().to_string())
                        .font(digits(size::SMALL))
                        .color(t.text_2)
                        // A fixed width: the page scrolls without a new layout.
                        .w(118.0)
                        .align(Align::Start)
                        .live_text(&s.range),
                ),
        )
        .child(small(
            "turn up",
            &CHEVRON_UP,
            "Previous message of the user",
            Box::new(move |app, tx| state::to_turn(app, &before, false, tx)),
        ))
        .child(small(
            "turn down",
            &icons::CHEVRON_DOWN,
            "Next message of the user",
            Box::new(move |app, tx| state::to_turn(app, &after, true, tx)),
        ))
        .child(el().w(1.0).h(20.0).fill(t.border_strong))
        .child(field);
    if searching {
        let count = s.find.hits.len();
        let label = if count == 0 {
            "No results".to_string()
        } else {
            format!(
                "{} of {}",
                fmt::number((s.find.at + 1) as f64),
                fmt::number(count as f64)
            )
        };
        parts = parts
            .child(text(label).font(digits(size::SMALL)).color(t.muted))
            .child(small(
                "hit up",
                &CHEVRON_UP,
                "Previous result",
                Box::new(move |app, tx| find::next(app, &up, false, tx)),
            ))
            .child(small(
                "hit down",
                &icons::CHEVRON_DOWN,
                "Next result",
                Box::new(move |app, tx| find::next(app, &down, true, tx)),
            ));
    }
    parts = parts
        .child(el().w(1.0).h(20.0).fill(t.border_strong))
        .child(
            widgets::button(t, "start", "Start", widgets::Look::Quiet, |_, tx| {
                state::to_start(tx)
            })
            .help("Jump to start"),
        )
        .child(
            widgets::button(t, "end", "End", widgets::Look::Quiet, move |app, tx| {
                state::to_end(app, &end, tx)
            })
            .help("Jump to end"),
        );
    row()
        .key("bar")
        .pin(Some(0.0), None, Some(0.0), Some(16.0))
        .justify_center()
        .child(glass::surface(t, glass::Level::Floating, 22.0).child(parts))
}

fn item_row(t: &Rc<Theme>, s: &Transcript, item: &Arc<Item>) -> El {
    let key = item.key.as_str();
    let panes = s.opened.get(key);
    let at = |p: Option<&Rc<Pane>>| p.map_or(0, |p| Rc::as_ptr(p) as usize);
    let current = s.find.current() == Some(key);
    let marked = s.marked.as_deref() == Some(key);
    let mut h = DefaultHasher::new();
    (
        item.hash,
        t.dark,
        &s.find.query,
        current,
        marked,
        s.busy(key),
    )
        .hash(&mut h);
    if let Some(p) = panes {
        // An opened row also shows what loaded after it opened.
        (
            at(p.input.as_ref()),
            at(p.result.as_ref()),
            s.raw.contains(key),
        )
            .hash(&mut h);
        s.full
            .get(key)
            .map(|full| full.each_ref().map(Option::is_some))
            .hash(&mut h);
    }
    (&s.id, panes.is_some()).hash(&mut h);
    memo(key, h.finish(), || {
        let inner = match &item.kind {
            Kind::Message(m) => message(t, s, item, m, current),
            Kind::Note(n) => note(t, s, item, n, current),
            Kind::Call(c) => call(t, s, item, c, current),
        };
        column(if marked {
            col().child(inner).child(
                el().absolute(-13.0, 6.0)
                    .w(3.0)
                    .h(18.0)
                    .radius(1.5)
                    .fill(t.accent),
            )
        } else {
            inner
        })
    })
}

type Act = fn(&mut App, &str, &str, &mut Tx);

fn link(t: &Theme, s: &Transcript, item: &Item, key: &str, label: String, act: Act) -> El {
    let (id, row) = (s.id.clone(), item.key.clone());
    text_link(t, key, label, move |app, tx| act(app, &id, &row, tx))
}

pub fn text_link(
    t: &Theme,
    key: &str,
    label: String,
    press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    el().key(key)
        .role("button")
        .label(label.clone())
        .focusable(true)
        .radius(4.0)
        .on_press(press)
        .cursor(rune::Cursor::Pointer)
        .child(text(label).font(size::SMALL).color(t.accent).truncate())
}

fn show_all(s: &Transcript, item: &Item, side: Side, body: &Body) -> String {
    if s.busy(&item.key)[side as usize] {
        return "Loading…".into();
    }
    match body.full_len {
        Some(n) if body.cut => format!("Show all ({} characters)", fmt::number(n as f64)),
        _ => "Show all".into(),
    }
}

fn hit_color(t: &Theme, current: bool) -> Color {
    t.warn.alpha(if current { 0.55 } else { 0.28 })
}

fn marked_text(t: &Theme, s: &Transcript, words: &str, current: bool) -> Vec<TextHighlight> {
    find::matches(words, &s.find.query)
        .into_iter()
        .take(500)
        .map(|r| TextHighlight::new(r, hit_color(t, current)))
        .collect()
}

fn prose(t: &Theme, s: &Transcript, source: &Arc<str>, ink: Color, current: bool) -> El {
    let style = MarkdownStyle::from_kit(&t.kit)
        .body_font(TextStyle::new(14.0, 450.0).lh(22.4))
        .text(ink)
        .code_block(t.surface, t.border)
        .highlight_bg(hit_color(t, current));
    let found = if s.find.query.is_empty() {
        Vec::new()
    } else {
        find::matches(source, &s.find.query)
    };
    let md = Markdown::from_shared(source.clone())
        .style(style)
        .selectable(true)
        .autolink(true)
        .hard_breaks(true)
        .html_as_text(true)
        .wrap_anywhere(true)
        .scroll_wide(true)
        .windowed(source.len() > 20_000)
        .highlights(found)
        .on_link_key(0)
        .on_link_tx(|_: &mut App, url: &str, tx| {
            if url.starts_with("https://") || url.starts_with("http://") {
                let _ = tx.open_url(url);
            }
        });
    col().w_full().max_w(PROSE).child(md.build(&t.kit).w_full())
}

fn message(t: &Theme, s: &Transcript, item: &Item, m: &Message, current: bool) -> El {
    let open = s.opened.contains_key(&item.key);
    let all;
    let source = match (&m.short, open) {
        (Some(short), false) => short,
        (_, true) if m.short.is_some() => match s.full(&item.key, Side::Input, &m.body) {
            Some(full) if !m.role.eq("ASSISTANT") => {
                all = Arc::from(crate::events::split_context(full).1);
                &all
            }
            Some(full) => full,
            None => &m.text,
        },
        _ => &m.text,
    };
    let mut head = row().center_y().gap(8.0).child(
        text(&*m.role)
            .font(TextStyle::new(11.5, 650.0).tracking(0.4))
            .color(t.text_2),
    );
    if m.error {
        head = head.child(text("error").font(size::CAPTION).color(t.bad));
    }
    head = head.child(text(&*m.time).font(digits(size::CAPTION)).color(t.muted));
    let mut c = col()
        .w_full()
        .gap(5.0)
        .child(head)
        .child(prose(t, s, source, t.text, current));
    if m.short.is_some() {
        let label = if open {
            "Show less".into()
        } else {
            show_all(s, item, Side::Input, &m.body)
        };
        c = c.child(row().child(link(t, s, item, "all", label, state::toggle)));
    }
    if m.user {
        col().w_full().py(8.0).child(
            c.radius(12.0)
                .fill(t.raised)
                .border(1.0, t.border)
                .px(16.0)
                .py(13.0),
        )
    } else {
        c.py(12.0)
    }
}

fn chevron(t: &Theme, open: bool) -> El {
    icons::icon(&icons::CHEVRON_RIGHT, 14.0, t.muted).rotate(if open {
        std::f32::consts::FRAC_PI_2
    } else {
        0.0
    })
}

fn note(t: &Theme, s: &Transcript, item: &Item, n: &Note, current: bool) -> El {
    let open = s.opened.contains_key(&item.key);
    let (id, key) = (s.id.clone(), item.key.clone());
    let head = row()
        .key("toggle")
        .role("button")
        .label(n.label.clone())
        .focusable(true)
        .expanded(open)
        .center_y()
        .gap(6.0)
        .h(27.0)
        .px(4.0)
        .radius(7.0)
        .hover(t.text.alpha(0.06))
        .on_press(move |app: &mut App, tx: &mut Tx| state::toggle(app, &id, &key, tx))
        .child(chevron(t, open))
        .child(text(&*n.label).font(size::SMALL).color(t.text_2));
    let mut c = col().w_full().py(8.0).child(row().child(head));
    if open {
        let source = s
            .full(&item.key, Side::Input, &n.body)
            .filter(|_| n.thinking)
            .unwrap_or(&n.text);
        let mut body = opened(t).child(prose(t, s, source, t.text_2, current));
        if n.thinking && s.is_partial(&item.key, Side::Input, &n.body) {
            body = body.child(row().pt(4.0).child(link(
                t,
                s,
                item,
                "all",
                show_all(s, item, Side::Input, &n.body),
                |app, id, key, _| state::load_full(app, id, key, Side::Input),
            )));
        }
        c = c.child(col().w_full().pl(10.0).pt(4.0).child(body));
    }
    c
}

/// What a call does, in the colour of its kind.
fn badge(t: &Theme, c: &Call, kind: &str) -> El {
    let ink = match c.kind {
        _ if c.failed => t.bad,
        "Read" | "Search" | "List" | "Fetch" => t.accent,
        "Edit" | "Write" => t.warn,
        "Run" => t.good,
        "Agent" | "Plan" if t.dark => t.chart[2],
        // The chart colour is too pale for small words on a light page.
        "Agent" | "Plan" => t.chart[2].mix(t.text, 0.45),
        _ => t.text_2,
    };
    row()
        .min_w(54.0)
        .max_w(180.0)
        .h(20.0)
        .px(7.0)
        .center()
        .radius(6.0)
        .fill(ink.alpha(if t.dark { 0.13 } else { 0.09 }))
        .child(
            text(kind)
                .font(TextStyle::new(11.5, 600.0))
                .color(ink)
                .truncate(),
        )
}

fn call(t: &Rc<Theme>, s: &Transcript, item: &Item, c: &Call, current: bool) -> El {
    let panes = s.opened.get(&item.key);
    let (id, key) = (s.id.clone(), item.key.clone());
    let words = &c.text;
    let kind = if c.kind.is_empty() { &c.name } else { c.kind };
    let mut line = row()
        .key("toggle")
        .role("button")
        .label(format!("{kind} {words}"))
        .focusable(true)
        .expanded(panes.is_some())
        .help(c.name.clone())
        .w_full()
        .h(27.0)
        .center_y()
        .gap(6.0)
        .px(4.0)
        .radius(7.0)
        .hover(t.text.alpha(0.06))
        .on_press(move |app: &mut App, tx: &mut Tx| state::toggle(app, &id, &key, tx))
        .child(chevron(t, panes.is_some()))
        .child(badge(t, c, kind))
        .child(
            text(words.as_str())
                .font(LINE)
                .color(if c.failed { t.bad } else { t.text })
                .truncate()
                .grow(1.0)
                .w(0.0)
                .text_highlights(marked_text(t, s, words, current)),
        );
    if c.failed {
        line = line.child(text("failed").font(size::CAPTION).color(t.bad));
    }
    line = line
        .child(text(&*c.took).font(digits(size::CAPTION)).color(t.muted))
        .child(text(&*c.time).font(digits(size::CAPTION)).color(t.muted));
    let mut out = col().w_full();
    if c.first {
        out = out.pt(8.0);
    }
    if c.last {
        out = out.pb(8.0);
    }
    if c.together > 1 {
        out = out.child(
            row().h(20.0).pl(24.0).center_y().child(
                text(format!("{} calls at the same time", c.together))
                    .font(size::CAPTION)
                    .color(t.muted),
            ),
        );
    }
    out = out.child(line);
    for (child, title) in &c.children {
        let id = child.clone();
        out = out.child(row().w_full().h(22.0).pl(24.0).child(text_link(
            t,
            child,
            format!("Open subagent: {title}"),
            move |app, _| app.go(Route::Session(id.clone())),
        )));
    }
    let Some(panes) = panes else { return out };
    let mut body = opened(t).gap(4.0);
    let label = |words: &str, mono: bool| {
        text(words)
            .font(if mono { LINE } else { size::CAPTION })
            .color(t.muted)
    };
    if let Some(p) = &panes.input {
        let raw = if s.raw.contains(&item.key) {
            "Show readable"
        } else {
            "Show as recorded"
        };
        body = body
            .child(
                row()
                    .gap(12.0)
                    .center_y()
                    .child(label(&c.name, true))
                    .child(link(t, s, item, "raw", raw.into(), |app, id, key, _| {
                        state::toggle_raw(app, id, key)
                    })),
            )
            .child(pane(t, s, "input", p, current));
    }
    match (&panes.result, &c.result) {
        (Some(p), Some(b)) => {
            let mut head = row().gap(12.0).center_y().child(label("Result", false));
            if s.is_partial(&item.key, Side::Result, b) {
                head = head.child(link(
                    t,
                    s,
                    item,
                    "all",
                    show_all(s, item, Side::Result, b),
                    |app, id, key, _| state::load_full(app, id, key, Side::Result),
                ));
            }
            body = body.child(head).child(pane(t, s, "result", p, current));
        }
        _ => body = body.child(label("No result in the log.", false)),
    }
    out.child(col().w_full().pl(10.0).pt(4.0).pb(10.0).child(body))
}

fn paint(t: &Theme, mark: Mark) -> (Option<Color>, Option<Color>) {
    match mark {
        Mark::Add => (Some(t.good.alpha(0.16)), None),
        Mark::Del => (Some(t.bad.alpha(0.16)), None),
        Mark::Gap | Mark::Name => (None, Some(t.muted)),
    }
}

/// Recorded text in a box that scrolls. A big text draws only the lines in view.
fn pane(t: &Rc<Theme>, s: &Transcript, key: &str, p: &Rc<Pane>, current: bool) -> El {
    let frame = col()
        .key(key)
        .w_full()
        .radius(9.0)
        .border(1.0, t.border)
        .fill(t.surface)
        .clip_rounded(9.0);
    if p.lines.is_empty() {
        let mut e = text(p.text.as_str())
            .font(CODE)
            .color(t.text)
            .wrap_anywhere()
            .selectable(true)
            .w_full();
        e = e
            .line_fills(
                p.marks
                    .iter()
                    .filter_map(|(r, m)| Some(LineFill::new(r.start, r.end).bg(paint(t, *m).0?))),
            )
            .spans(
                p.marks
                    .iter()
                    .filter_map(|(r, m)| Some(Span::new(r.start, r.end).color(paint(t, *m).1?)))
                    .collect::<Vec<_>>(),
            )
            .text_highlights(marked_text(t, s, &p.text, current));
        return frame.child(
            col()
                .key("scroll")
                .w_full()
                .max_h(360.0)
                .scroll(ScrollSpec::default())
                .child(col().w_full().px(10.0).py(8.0).child(e)),
        );
    }
    let (t2, p2, query) = (t.clone(), p.clone(), s.find.query.clone());
    let lines = col()
        .key("lines")
        .w_full()
        .growth(GrowthSpec::default())
        .selection_group(true)
        .virtual_rows(
            p.lines.len(),
            18.0,
            |_: &App, i| i.to_string().into(),
            move |_: &App, i| {
                let range = p2.lines[i].clone();
                let words = &p2.text[range.clone()];
                // One line can be a whole file.
                let cut = words
                    .char_indices()
                    .nth(4000)
                    .map_or(words.len(), |(at, _)| at);
                let words = &words[..cut];
                let mut e = text(if words.is_empty() { " " } else { words })
                    .font(CODE)
                    .color(t2.text)
                    .wrap_anywhere()
                    .selectable(true)
                    .w_full()
                    .text_highlights(
                        find::matches(words, &query)
                            .into_iter()
                            .map(|r| TextHighlight::new(r, hit_color(&t2, current))),
                    );
                let mut line = row().w_full().px(10.0);
                if let Some((r, mark)) = p2.mark_at(range.start) {
                    let (fill, ink) = paint(&t2, *mark);
                    if let Some(ink) = ink {
                        e = e.spans(vec![Span::new(0, r.len().min(words.len())).color(ink)]);
                    }
                    if let Some(fill) = fill {
                        line = line.fill(fill);
                    }
                }
                line.child(e)
            },
        );
    frame.child(
        col()
            .key("scroll")
            .w_full()
            .h(360.0)
            .scroll(ScrollSpec::default())
            .child(lines),
    )
}
