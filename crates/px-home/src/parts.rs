//! Small parts that only Home uses.

use std::hash::Hash;

use px_ui::theme::{digits, size};
use px_ui::widgets::{self, Look};
use px_ui::{App, Theme, motion};
use rune::{Color, El, Link, Span, Tx, col, el, rich, row, text};

/// Text with links, written as "Open a project in [Work] and ..".
pub fn linked(t: &Theme, content: &str, go: impl Fn(&mut App) + 'static) -> El {
    let (mut plain, mut spans, mut links) = (String::new(), Vec::new(), Vec::new());
    for (i, part) in content.split(['[', ']']).enumerate() {
        let start = plain.len();
        plain.push_str(part);
        if i % 2 == 1 {
            spans.push(Span::new(start, plain.len()).color(t.accent));
            links.push(Link::new(start..plain.len(), part));
        }
    }
    let line = rich(plain, spans)
        .font(size::BODY)
        .color(t.text_2)
        .wrap()
        .w_full();
    links
        .into_iter()
        .fold(line, El::link)
        .on_link(move |app: &mut App, _, _| go(app))
}

/// Text that acts as a link.
pub fn link(
    t: &Theme,
    key: impl Into<String>,
    label: &str,
    press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    row()
        .key(key.into())
        .role("link")
        .label(label)
        .focusable(true)
        .radius(5.0)
        .hover(t.accent_soft)
        .on_press(press)
        .child(text(label).font(size::BODY).color(t.accent))
}

/// Space that pushes the next part to the right edge.
pub fn push() -> El {
    el().grow(1.0)
}

pub fn caption(t: &Theme, s: &str) -> El {
    text(s).font(size::CAPTION).color(t.muted)
}

/// A value at the right edge of a table column.
pub fn cell(width: f32, value: impl Into<String>, ink: Color) -> El {
    row()
        .w(width)
        .justify_end()
        .child(text(value.into()).font(digits(size::BODY)).color(ink))
}

/// The heading of a table: the first column takes the room.
pub fn columns(t: &Theme, first: &str, others: &[(&str, f32)]) -> El {
    others.iter().fold(
        row()
            .w_full()
            .h(26.0)
            .px(8.0)
            .gap(10.0)
            .center_y()
            .child(caption(t, first).grow(1.0).w(0.0)),
        |line, (name, width)| line.child(row().w(*width).justify_end().child(caption(t, name))),
    )
}

/// One line of a table that opens something.
pub fn line(
    t: &Theme,
    key: impl Into<String>,
    label: &str,
    press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    row()
        .key(key.into())
        .role("button")
        .label(label)
        .focusable(true)
        .w_full()
        .min_h(36.0)
        .px(8.0)
        .gap(10.0)
        .center_y()
        .radius(8.0)
        .hover(t.hover)
        .on_press(press)
}

/// A thin bar, `part` from 0 to 1.
pub fn bar(t: &Theme, part: f64, color: Color) -> El {
    el().w_full().h(3.0).radius(1.5).fill(t.grid).child(
        el().key("part")
            .h(3.0)
            .radius(1.5)
            .fill(color)
            .w_frac(part.clamp(0.0, 1.0) as f32)
            .motion(motion::GROW),
    )
}

pub fn dot(color: Color) -> El {
    el().size(9.0, 9.0).radius(4.5).fill(color)
}

pub fn monogram(t: &Theme, name: &str) -> El {
    row()
        .size(24.0, 24.0)
        .center()
        .radius(7.0)
        .fill(t.selected)
        .child(caption(t, &crate::data::monogram(name)).color(t.text_2))
}

/// Figures in the detail panel: (name, value, note).
pub fn figures(t: &Theme, figures: Vec<(&str, String, String)>) -> El {
    el().w_full()
        .gaps(10.0, 10.0)
        .equal_columns(2)
        .children(figures.into_iter().map(|(name, value, note)| {
            col()
                .padding(13.0)
                .gap(3.0)
                .radius(11.0)
                .fill(t.text.alpha(0.05))
                .child(widgets::muted(t, name))
                .child(
                    text(value)
                        .font(digits(size::TITLE))
                        .color(t.text)
                        .truncate(),
                )
                .child(caption(t, &note).wrap())
        }))
}

pub fn action(
    t: &Theme,
    label: &str,
    main: bool,
    press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    widgets::button(
        t,
        label,
        label,
        if main { Look::Main } else { Look::Plain },
        press,
    )
}

/// `rune::memo` that also follows the theme.
pub fn kept(t: &Theme, key: &'static str, version: impl Hash, build: impl FnOnce() -> El) -> El {
    rune::memo(key, (t.dark, t.glass, version), build)
}
