//! "Compare with": the button, and the calendar that floats below it.

use std::rc::Rc;

use px_ui::theme::{digits, size};
use px_ui::widgets;
use px_ui::{App, Theme, glass, icons, motion};
use rune::{Align, El, Icon, Key, LiveShape, Side, col, el, row, text};

use crate::model::{Facts, PRESETS, Periods, calendar, calendar_start, compare_label, valid_vs};
use crate::view::{TrendsState, button_like, set_vs};

static CALENDAR: Icon = Icon::svg(
    "calendar",
    r##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="3" y="4.5" width="18" height="16" rx="2.5"/><path d="M3 9.5h18M8 2.5v4M16 2.5v4"/></svg>"##,
);
static LEFT: Icon = Icon::svg(
    "chevron-left",
    r##"<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round"><path d="m15 18-6-6 6-6"/></svg>"##,
);

const BUTTON: &str = "trends compare";
const CELL: [f32; 2] = [36.0, 32.0];

fn state(app: &mut App) -> &mut TrendsState {
    app.slot_mut()
}

pub fn button(t: &Theme, p: &Periods, vs: &str, open: bool, narrow: bool) -> El {
    let (label, when) = compare_label(p, vs);
    let start = calendar_start(p);
    let look = row()
        .h(32.0)
        .px(12.0)
        .gap(7.0)
        .center_y()
        .radius(9.0)
        .fill(t.raised)
        .border(1.0, t.border_strong)
        .hover(t.text.alpha(0.07))
        .child(icons::icon(&CALENDAR, 16.0, t.text_2))
        .child(text(label.clone()).font(size::STRONG).color(t.text))
        .children(when.filter(|_| !narrow).map(|w| widgets::muted(t, w)));
    button_like(
        look,
        BUTTON.into(),
        &format!("Compare with. Now: {label}"),
        move |app, _| {
            let s = state(app);
            s.picker = if s.picker.is_some() {
                None
            } else {
                Some(start)
            };
        },
    )
    .has_popup(rune::HasPopup::Dialog)
    .expanded(open)
}

/// The calendar in `Screen::layer`. `day` is in the month that shows.
pub fn panel(t: &Theme, facts: &Facts, p: &Periods, vs: &str, day: i64, narrow: bool) -> El {
    let vs = valid_vs(vs);
    let month = calendar(facts, p, day);
    let choice = |key: &str, label: &str| {
        let on = vs == key;
        let look = row()
            .h(30.0)
            .px(9.0)
            .center_y()
            .radius(7.0)
            .fill(if on {
                t.accent.alpha(0.24)
            } else {
                rune::Color::TRANSPARENT
            })
            .hover(t.text.alpha(0.08))
            .child(
                text(label.to_string())
                    .font(if on { size::STRONG } else { size::BODY })
                    .color(if on { t.text } else { t.text_2 }),
            );
        let vs = key.to_string();
        let e = button_like(look, format!("vs {key}"), label, move |app, tx| {
            set_vs(app, &vs);
            tx.focus(BUTTON, false);
        })
        .a11y_selected(on);
        if on { e.autofocus() } else { e }
    };
    let turn = |key: &str, icon: &'static Icon, label: &str, to: Option<i64>| {
        let look = widgets::icon_button(t, key, icon, label, move |app, _| {
            if let Some(day) = to {
                state(app).picker = Some(day)
            }
        });
        if to.is_none() {
            look.disabled(true).focusable(false).opacity(0.25)
        } else {
            look
        }
    };
    let presets = if narrow {
        row().w_full().flex_wrap().gap(2.0)
    } else {
        col().w(140.0).gap(2.0)
    }
    .children(PRESETS.iter().map(|x| choice(x.0, x.1)));

    let (first, last, length) = (
        month.days[0].day,
        month.days[month.days.len() - 1].day,
        p.length,
    );
    let hint = rune::runtime_slot(
        Rc::<LiveShape>::default,
        None::<fn(&mut Rc<LiveShape>, u64)>,
    )
    .borrow()
    .clone();
    hint.update(|shape| shape);
    let place = {
        let blanks = month.blanks as i64;
        move |day: i64| {
            let at = day - first + blanks;
            [(at % 7) as f32 * CELL[0], (at / 7) as f32 * (CELL[1] + 2.0)]
        }
    };
    let cells = month.days.iter().map(|d| {
        let [x, y] = place(d.day);
        let number = text((d.day - first + 1).to_string())
            .font(digits(size::SMALL))
            .color(if d.off { t.muted } else { t.text })
            .align(Align::Center);
        let mut look = col()
            .absolute(x, y)
            .size(CELL[0], CELL[1])
            .center()
            .pb(3.0)
            .child(number);
        if d.then {
            look = look.fill(t.accent.alpha(0.22));
        }
        if d.now {
            look = look.child(
                el().absolute(0.0, CELL[1] - 2.0)
                    .size(CELL[0], 2.0)
                    .fill(t.text.alpha(0.24)),
            );
        }
        if d.heat > 0.0 {
            look = look.child(
                el().absolute(CELL[0] / 2.0 - 2.0, CELL[1] - 8.0)
                    .size(4.0, 4.0)
                    .radius(2.0)
                    .fill(t.accent.alpha(d.heat)),
            );
        }
        if d.off {
            return look
                .key(format!("day {}", d.day))
                .opacity(0.35)
                .a11y_hidden();
        }
        let (pick, day, hint, color, edge) = (
            d.key.clone(),
            d.day,
            hint.clone(),
            t.accent.alpha(0.34),
            t.accent,
        );
        button_like(look, format!("day {day}"), &d.label, move |app, tx| {
            set_vs(app, &pick);
            tx.focus(BUTTON, false);
        })
        .a11y_selected(d.key == vs)
        .on_hover_change_any(move |inside, tx| {
            tx.live_only();
            hint.update(|mut shape| {
                if !inside {
                    return shape;
                }
                for d in (day - length + 1).max(first)..=day {
                    let [x, y] = place(d);
                    shape = shape.rect([x, y, CELL[0], CELL[1]], color);
                }
                let [x, y] = place(day);
                shape.rect([x, y + CELL[1] - 2.0, CELL[0], 2.0], edge)
            });
        })
        .on_key_any(move |event, tx| {
            let step = match event.key {
                Key::Left => -1,
                Key::Right => 1,
                Key::Up => -7,
                Key::Down => 7,
                _ => return false,
            };
            if (first..=last).contains(&(day + step)) {
                tx.focus(format!("day {}", day + step), true);
            }
            true
        })
    });
    let rows = (month.blanks + month.days.len()).div_ceil(7) as f32;
    let days = el()
        .size(7.0 * CELL[0], rows * (CELL[1] + 2.0))
        .child(
            el().key("hint")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .live_shape(&hint),
        )
        .children(cells);
    let names = row()
        .children(["M", "T", "W", "T", "F", "S", "S"].map(|d| {
            text(d)
                .w(CELL[0])
                .font(size::CAPTION)
                .color(t.muted)
                .align(Align::Center)
        }))
        .a11y_hidden();
    let head = row()
        .w_full()
        .center_y()
        .justify_between()
        .child(turn("month before", &LEFT, "Month before", month.before))
        .child(choice(&month.key, &month.name).help("Compare with this whole month"))
        .child(turn(
            "month after",
            &icons::CHEVRON_RIGHT,
            "Month after",
            month.after,
        ));
    let about = format!(
        "A day picks the {length} days that end on it. The name picks the whole month. Dots show how much you used."
    );
    let month = col()
        .w(7.0 * CELL[0])
        .gap(6.0)
        .child(head)
        .child(names)
        .child(days)
        .child(text(about).font(size::CAPTION).color(t.muted).wrap());
    let line = if narrow {
        el().w_full().h(1.0)
    } else {
        el().w(1.0).h_full()
    }
    .fill(t.border);
    let inside = if narrow {
        col().w(7.0 * CELL[0])
    } else {
        row().items_stretch()
    }
    .gap(14.0)
    .child(presets)
    .child(line)
    .child(month);
    glass::surface(t, glass::Level::Floating, 16.0)
        .key("compare with")
        .role("dialog")
        .label("Compare with")
        .padding(14.0)
        .anchored(
            BUTTON,
            Side::Bottom,
            if narrow { Align::Start } else { Align::End },
            8.0,
        )
        .transition(motion::popover())
        .modal_tx(true, |app: &mut App, tx| {
            state(app).picker = None;
            tx.focus(BUTTON, false);
        })
        .child(inside)
}
