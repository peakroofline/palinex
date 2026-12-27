//! Small parts that the four tabs share.

use px_ui::theme::{digits, size};
use px_ui::widgets::{self, Look};
use px_ui::{App, Theme, icons, motion};
use rune::{Align, Color, El, IntoTextStr, TextEdit, Tx, col, el, row, text};
use rune_kit::{Checkbox, NumberField, NumberFieldState, TextArea, TextInput};

use crate::state::Compare;

/// A button that can be off. It stays in its place and says why in a tooltip.
pub fn button_if(
    t: &Theme,
    on: bool,
    key: &str,
    label: &str,
    look: Look,
    press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    let button = widgets::button(t, key, label, look, press);
    if on {
        button
    } else {
        button.disabled(true).opacity(0.45)
    }
}

/// Text that acts.
pub fn link(
    t: &Theme,
    key: &str,
    label: impl IntoTextStr,
    press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    row()
        .key(key)
        .role("button")
        .focusable(true)
        .radius(6.0)
        .py(2.0)
        .hover_group()
        .on_press(press)
        .child(
            text(label)
                .font(size::SMALL)
                .color(t.accent)
                .group_opacity(1.0, 0.75),
        )
}

/// A muted line that wraps.
pub fn note(t: &Theme, s: impl IntoTextStr) -> El {
    widgets::muted(t, s).wrap()
}

pub fn mono(t: &Theme, s: impl IntoTextStr) -> El {
    text(s).font(size::SMALL.mono()).color(t.text_2)
}

pub fn figure(t: &Theme, s: impl IntoTextStr) -> El {
    text(s).font(digits(size::SMALL)).color(t.text_2)
}

/// A message in a tinted box: an error, a warning or good news.
pub fn message(color: Color, t: &Theme, s: impl IntoTextStr) -> El {
    row()
        .w_full()
        .px(13.0)
        .py(9.0)
        .radius(10.0)
        .fill(color.alpha(0.10))
        .border(1.0, color.alpha(0.22))
        .transition(motion::row())
        .child(
            text(s)
                .font(size::SMALL)
                .color(t.text)
                .wrap()
                .selectable(true)
                .grow(1.0)
                .w(0.0),
        )
}

/// Text as it is, such as a prompt or an answer.
pub fn code(t: &Theme, s: impl IntoTextStr) -> El {
    col()
        .w_full()
        .max_h(340.0)
        .radius(9.0)
        .fill(t.hover)
        .border(1.0, t.border)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        })
        .child(
            text(s)
                .font(size::CAPTION.mono().lh(17.0))
                .color(t.text_2)
                .wrap()
                .selectable(true)
                .w_full()
                .px(12.0)
                .py(10.0),
        )
}

/// A line that opens what is below it.
pub fn disclosure(
    t: &Theme,
    key: &str,
    label: &str,
    open: bool,
    toggle: impl Fn(&mut App) + 'static,
    content: impl FnOnce() -> El,
) -> El {
    let head = row()
        .key(key)
        .role("button")
        .label(label.to_string())
        .focusable(true)
        .expanded(open)
        .center_y()
        .gap(5.0)
        .self_start()
        .py(3.0)
        .radius(6.0)
        .hover_group()
        .on_press(move |app: &mut App, _: &mut Tx| toggle(app))
        .child(
            el().size(14.0, 14.0)
                .center()
                .rotate(if open {
                    std::f32::consts::FRAC_PI_2
                } else {
                    0.0
                })
                .child(icons::icon(&icons::CHEVRON_RIGHT, 13.0, t.muted)),
        )
        .child(
            text(label.to_string())
                .font(size::SMALL)
                .color(t.muted)
                .group_color(t.text),
        );
    let body = open.then(|| {
        el().key(format!("{key} open"))
            .w_full()
            .transition(motion::row())
            .child(content())
    });
    col().w_full().gap(10.0).child(head).children(body)
}

pub fn check(
    t: &Theme,
    key: &str,
    label: &str,
    on: bool,
    toggle: impl Fn(&mut App) + 'static,
) -> El {
    Checkbox::new(on)
        .label(label)
        .wrap()
        .on_toggle(toggle)
        .build(&t.kit)
        .key(key)
        .max_w_full()
}

/// A control with its name above and a hint below.
pub fn field(t: &Theme, name: &str, control: El, hint: &str) -> El {
    let c = col()
        .gap(5.0)
        .child(text(name.to_string()).font(size::SMALL).color(t.text_2))
        .child(control);
    if hint.is_empty() {
        c
    } else {
        c.child(
            text(hint.to_string())
                .font(size::CAPTION)
                .color(t.muted)
                .wrap(),
        )
    }
}

/// The state of a field: a function without captures, so it can be stored.
pub type Of<T> = fn(&mut Compare) -> &mut T;

pub fn input(
    t: &Theme,
    name: &str,
    placeholder: &str,
    edit: &TextEdit,
    of: Of<TextEdit>,
) -> TextInput {
    let _ = t;
    TextInput::new(edit)
        .label(name)
        .placeholder(placeholder)
        .width(None)
        .on_edit(move |app: &mut App| of(app.slot_mut()))
}

pub fn area(
    name: &str,
    placeholder: &str,
    rows: usize,
    edit: &TextEdit,
    of: Of<TextEdit>,
) -> TextArea {
    TextArea::new(edit)
        .label(name)
        .placeholder(placeholder)
        .rows(rows)
        .width(None)
        .on_edit(move |app: &mut App| of(app.slot_mut()))
}

pub fn number(
    t: &Theme,
    name: &str,
    range: std::ops::RangeInclusive<f64>,
    step: f64,
    value: &NumberFieldState,
    of: Of<NumberFieldState>,
) -> El {
    let field = NumberField::new(value)
        .label(name)
        .range(range)
        .step(step)
        .stepper(true)
        .width(None);
    let field = if step.fract() == 0.0 {
        field.integer()
    } else {
        field
    };
    field
        .on_edit(move |app: &mut App| of(app.slot_mut()))
        .build(&t.kit)
}

/// A card to pick from a grid.
pub fn pick_card(
    t: &Theme,
    key: &str,
    title: &str,
    about: &str,
    picked: bool,
    leads_away: bool,
    press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    let card = col()
        .key(key)
        .role("button")
        .label(format!("{title}. {about}"))
        .focusable(true)
        .checked(picked)
        .min_h(56.0)
        .justify_center()
        .gap(3.0)
        .px(13.0)
        .py(9.0)
        .radius(11.0)
        .hover(t.text.alpha(0.05))
        .press_scale(0.985)
        .on_press(press)
        .child(
            text(title.to_string())
                .font(size::STRONG)
                .color(t.text)
                .wrap(),
        )
        .child(
            text(about.to_string())
                .font(size::CAPTION)
                .color(t.muted)
                .wrap(),
        );
    match (picked, leads_away) {
        (true, _) => card.fill(t.accent_soft).border(1.0, t.accent),
        (_, true) => card.border(1.0, t.border_strong).border_dash(4.0, 3.0),
        _ => card.fill(t.surface).border(1.0, t.border),
    }
}

/// Cards in columns, as many as fit.
pub fn pick_grid(cards: Vec<El>) -> El {
    el().w_full()
        .auto_fill_columns(210.0)
        .gap(8.0)
        .children(cards)
}

pub fn tag(t: &Theme, label: impl IntoTextStr) -> El {
    widgets::pill(label, t.muted).border(1.0, t.border)
}

/// The colour of a state of a run, a task or a check.
pub fn state_color(t: &Theme, status: &str) -> Color {
    match status {
        "completed" | "passed" | "validated" | "verified" | "available" | "ready" => t.good,
        "failed" | "error" | "failed_validation" | "provider_failure" | "missing" => t.bad,
        "running" | "queued" => t.accent,
        "budget_exhausted" | "partially_completed" | "cancelled" | "partial" => t.warn,
        _ => t.muted,
    }
}

// ---- Tables ----

#[derive(Clone, Copy)]
pub enum Wide {
    Fix(f32),
    Share(f32, f32),
}

#[derive(Clone, Copy)]
pub struct Column {
    pub name: &'static str,
    pub wide: Wide,
    pub right: bool,
}

/// Numbers stand at the right, words at the left.
pub const fn number_col(name: &'static str, wide: f32) -> Column {
    Column {
        name,
        wide: Wide::Fix(wide),
        right: true,
    }
}
pub const fn word_col(name: &'static str, wide: f32) -> Column {
    Column {
        name,
        wide: Wide::Fix(wide),
        right: false,
    }
}
/// Takes a share of the free width, and at least `min`.
pub const fn free_col(name: &'static str, share: f32, min: f32) -> Column {
    Column {
        name,
        wide: Wide::Share(share, min),
        right: false,
    }
}

pub fn cells(columns: &[Column], cells: impl IntoIterator<Item = El>) -> El {
    row().w_full().center_y().gap(14.0).px(14.0).children(
        columns
            .iter()
            .zip(cells)
            .enumerate()
            .map(|(i, (column, cell))| {
                let place = row().key(i.to_string()).center_y();
                let place = match column.wide {
                    Wide::Fix(w) => place.w(w),
                    Wide::Share(share, min) => {
                        place.grow(share).shrink().w(0.0).flex_basis(min).min_w(min)
                    }
                };
                if column.right {
                    place.justify_end().child(cell)
                } else {
                    place.child(cell)
                }
            }),
    )
}

/// A table that scrolls sideways when the window is too narrow for it.
pub fn table(t: &Theme, key: &str, columns: &[Column], rows: impl IntoIterator<Item = El>) -> El {
    let least: f32 = columns
        .iter()
        .map(|c| match c.wide {
            Wide::Fix(w) | Wide::Share(_, w) => w + 14.0,
        })
        .sum::<f32>()
        + 14.0;
    let head = cells(
        columns,
        columns.iter().map(|c| {
            text(c.name)
                .font(size::CAPTION)
                .color(t.muted)
                .align(if c.right { Align::End } else { Align::Start })
        }),
    )
    .h(32.0)
    .border_sides([0.0, 0.0, 1.0, 0.0], t.border);
    let body = col()
        .grow(1.0)
        .w(0.0)
        .min_w(least)
        .child(head)
        .children(rows);
    row()
        .key(key)
        .w_full()
        .scroll_x()
        .radius(12.0)
        .fill(t.surface)
        .border(1.0, t.border)
        .child(body)
}

/// One line of a table. `last` leaves out the rule below it.
pub fn line(t: &Theme, last: bool, content: El) -> El {
    let line = content.min_h(40.0).py(8.0);
    if last {
        line
    } else {
        line.border_sides([0.0, 0.0, 1.0, 0.0], t.border)
    }
}

pub fn bullet(t: &Theme, s: impl IntoTextStr) -> El {
    row()
        .w_full()
        .items_start()
        .gap(9.0)
        .child(
            el().size(4.0, 4.0)
                .mt(7.0)
                .radius(2.0)
                .fill(t.muted)
                .a11y_hidden(),
        )
        .child(
            text(s)
                .font(size::SMALL)
                .color(t.text_2)
                .wrap()
                .grow(1.0)
                .w(0.0),
        )
}

/// Short facts in one line, with dots between them.
pub fn facts(t: &Theme, parts: impl IntoIterator<Item = El>) -> El {
    let mut line = row().w_full().flex_wrap().center_y().gap(7.0);
    for (i, part) in parts.into_iter().enumerate() {
        if i > 0 {
            line = line.child(widgets::muted(t, "·").a11y_hidden());
        }
        line = line.child(part);
    }
    line
}

pub fn notice(t: &Theme, notice: &Option<crate::state::Notice>) -> Option<El> {
    notice
        .as_ref()
        .map(|n| message(if n.bad { t.bad } else { t.accent }, t, &*n.text))
}
