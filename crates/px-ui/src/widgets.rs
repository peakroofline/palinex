//! Parts that every page uses. Keep pages calm: one heading, plain cards,
//! room between them.

use rune::{Align, Color, El, Icon, IntoTextStr, Shadow, Tx, col, el, row, text};
use rune_kit::{ScrollBar, Skeleton};

use crate::api::ApiError;
use crate::app::App;
use crate::theme::{Theme, digits, size};
use crate::{icons, motion};

/// What a screen gives the shell. `layer` holds dialogs, menus and drawers;
/// the shell draws them above everything.
pub struct Screen {
    pub body: El,
    pub layer: Vec<El>,
}

impl From<El> for Screen {
    fn from(body: El) -> Self {
        Self {
            body,
            layer: Vec::new(),
        }
    }
}

/// The scrolling page below the top bar. Content is at most 1180 wide.
pub fn page(t: &Theme, key: &str, children: impl IntoIterator<Item = El>) -> El {
    let content = col()
        .w_full()
        .max_w(1180.0)
        .px(28.0)
        .gap(18.0)
        .pt(68.0)
        .pb(48.0)
        .children(children);
    col()
        .key(key)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        // A solid ground lets a scroll copy pixels. Glass needs the backdrop.
        .fill(if t.glass { Color::TRANSPARENT } else { t.bg })
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        })
        .center_y()
        .child(content)
        .scroll_bar(&t.kit)
}

/// A card on a dark page catches light at its top. On a light page it has a
/// small shadow.
pub fn lift(t: &Theme) -> Shadow {
    let (blur, color) = if t.dark {
        (0.0, Color::WHITE.alpha(0.04))
    } else {
        (3.0, Color::BLACK.alpha(0.045))
    };
    Shadow {
        x: 0.0,
        y: 1.0,
        blur,
        spread: 0.0,
        color,
        inset: t.dark,
    }
}

pub fn card(t: &Theme) -> El {
    col()
        .w_full()
        .radius(14.0)
        .fill(t.surface)
        .border(1.0, t.border)
        .box_shadow(lift(t))
        .padding(18.0)
        .gap(12.0)
}

/// A card with a title, and optionally something at the right of it.
pub fn section(t: &Theme, title: &str, side: Option<El>) -> El {
    let head = row()
        .w_full()
        .center_y()
        .gap(12.0)
        .child(heading(t, title))
        .child(el().grow(1.0));
    card(t).child(match side {
        Some(side) => head.child(side),
        None => head,
    })
}

pub fn title(t: &Theme, s: impl IntoTextStr) -> El {
    text(s).font(size::TITLE).color(t.text)
}
pub fn heading(t: &Theme, s: impl IntoTextStr) -> El {
    text(s).font(size::HEADING).color(t.text)
}
pub fn body(t: &Theme, s: impl IntoTextStr) -> El {
    text(s).font(size::BODY).color(t.text_2).wrap()
}
pub fn strong(t: &Theme, s: impl IntoTextStr) -> El {
    text(s).font(size::STRONG).color(t.text)
}
pub fn muted(t: &Theme, s: impl IntoTextStr) -> El {
    text(s).font(size::SMALL).color(t.muted)
}

/// One figure with its name, and a line below it.
pub fn stat(t: &Theme, name: &str, value: impl IntoTextStr, note: Option<String>) -> El {
    let c = card(t)
        .grow(1.0)
        .w(0.0)
        .min_w(150.0)
        .gap(4.0)
        .padding(16.0)
        .child(muted(t, name))
        .child(text(value).font(digits(size::FIGURE)).color(t.text));
    match note {
        Some(note) => c.child(muted(t, note).truncate()),
        None => c,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Main,
    Plain,
    Quiet,
    Danger,
}

/// A button. Give it a key that is unique on the page.
pub fn button(
    t: &Theme,
    key: &str,
    label: &str,
    look: Look,
    press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    let (fill, ink, line) = match look {
        Look::Main => (t.accent_solid, Color::WHITE, Color::TRANSPARENT),
        Look::Plain => (t.raised, t.text, t.border_strong),
        Look::Quiet => (Color::TRANSPARENT, t.text_2, Color::TRANSPARENT),
        Look::Danger => (t.bad.alpha(0.14), t.bad, Color::TRANSPARENT),
    };
    let hover = match look {
        Look::Main => Color::WHITE.alpha(0.12),
        Look::Danger => t.bad.alpha(0.22),
        Look::Plain | Look::Quiet => t.text.alpha(0.07),
    };
    row()
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .h(32.0)
        .px(13.0)
        .gap(7.0)
        .center()
        .radius(9.0)
        .fill(fill)
        .border(1.0, line)
        .hover(hover)
        .motion(motion::SNAP)
        .press_scale(0.97)
        .on_press(press)
        .child(text(label).font(size::STRONG).color(ink))
}

/// A square button with only an icon. `label` is read aloud.
pub fn icon_button(
    t: &Theme,
    key: &str,
    icon: &'static Icon,
    label: &str,
    press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .size(32.0, 32.0)
        .center()
        .radius(9.0)
        .hover(t.text.alpha(0.08))
        .press_scale(0.94)
        .on_press(press)
        .child(icons::icon(icon, 17.0, t.text_2))
}

/// A row of choices. The marker slides to the picked one.
pub fn segmented(
    t: &Theme,
    key: &str,
    choices: &[&str],
    picked: usize,
    pick: impl Fn(&mut App, usize, &mut Tx) + Clone + 'static,
) -> El {
    rune_kit::SegmentedControl::new(choices, Some(picked))
        .key(key)
        .fit()
        .on_pick(pick)
        .build(&t.kit)
}

/// The small title above a group, in capitals.
pub fn eyebrow(t: &Theme, s: &str) -> El {
    text(s.to_uppercase()).font(size::EYEBROW).color(t.muted)
}

/// Opens and closes the filters below a search, and says how many are on.
pub fn filters_button(
    t: &Theme,
    open: bool,
    on: usize,
    press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    let label = match on {
        0 => "Filters".to_string(),
        n => format!("Filters, {n} on"),
    };
    let button = row()
        .key("filters")
        .role("button")
        .label(label)
        .focusable(true)
        .expanded(open)
        .h(32.0)
        .px(10.0)
        .gap(6.0)
        .center()
        .radius(9.0)
        .border(1.0, t.border)
        .fill(if open { t.selected } else { t.raised })
        .hover(t.hover)
        .motion(motion::SNAP)
        .on_press(press)
        .child(icons::icon(&icons::FILTERS, 14.0, t.text_2))
        .child(text("Filters").font(size::BODY).color(t.text_2));
    match on {
        0 => button,
        n => button.child(
            row()
                .min_w(17.0)
                .h(17.0)
                .px(5.0)
                .center()
                .radius(8.5)
                .fill(t.accent_soft)
                .child(
                    text(n.to_string())
                        .font(digits(size::CAPTION))
                        .color(t.accent),
                ),
        ),
    }
}

/// One filter that is on. A press takes it away.
pub fn filter_chip(
    t: &Theme,
    key: &str,
    label: &str,
    press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    row()
        .key(format!("chip {key}"))
        .role("button")
        .label(format!("Remove filter: {label}"))
        .focusable(true)
        .max_w_full()
        .h(24.0)
        .pl(10.0)
        .pr(7.0)
        .gap(5.0)
        .center_y()
        .radius(12.0)
        .border(1.0, t.border)
        .fill(t.raised)
        .hover(t.hover)
        .on_press(press)
        .child(text(label).font(size::SMALL).color(t.text_2).truncate())
        .child(icons::icon(&icons::CLOSE, 11.0, t.muted))
}

/// The filters that open below a search, or while they are closed the ones
/// that are on.
pub fn filters(open: bool, all: El, on: Vec<El>) -> El {
    let details = motion::details(
        col()
            .key("filter fields")
            .w_full()
            .child(col().w_full().pt(8.0).gap(8.0).child(all)),
        open,
    );
    let details = if open { details } else { details.inert() };
    let c = col().w_full().child(details);
    if open || on.is_empty() {
        return c;
    }
    c.child(
        row()
            .key("filter chips")
            .w_full()
            .pt(8.0)
            .flex_wrap()
            .gaps(6.0, 6.0)
            .children(on),
    )
}

/// A small label with a tint, such as a state.
pub fn pill(label: impl IntoTextStr, color: Color) -> El {
    row()
        .h(20.0)
        .px(8.0)
        .center()
        .radius(10.0)
        .fill(color.alpha(0.15))
        .child(text(label).font(size::CAPTION).color(color))
}

pub fn skeleton(t: &Theme, width: f32, height: f32) -> El {
    Skeleton::new()
        .size(width, height)
        .radius(8.0)
        .build(&t.kit)
}

/// Grey blocks in the place of a card whose data loads for the first time.
pub fn card_loading(t: &Theme, height: f32) -> El {
    card(t).h(height).children(
        [(160.0, 16.0), (320.0, 12.0), (240.0, 12.0)]
            .map(|(w, h)| skeleton(t, w, h).key(format!("loading {w}"))),
    )
}

/// Why something is empty, and what to do next.
pub fn empty(t: &Theme, headline: &str, help: &str, action: Option<El>) -> El {
    let c = col()
        .w_full()
        .center()
        .gap(8.0)
        .py(40.0)
        .transition(motion::page())
        .child(strong(t, headline))
        .child(body(t, help).max_w(440.0).align(Align::Center));
    match action {
        Some(action) => c.child(el().h(4.0)).child(action),
        None => c,
    }
}

pub fn failed(t: &Theme, error: &ApiError, path: impl Into<String>) -> El {
    let path = path.into();
    row()
        .w_full()
        .center_y()
        .gap(12.0)
        .padding(14.0)
        .radius(12.0)
        .fill(t.bad.alpha(0.10))
        .border(1.0, t.bad.alpha(0.25))
        .child(icons::icon(&icons::WARNING, 18.0, t.bad))
        .child(body(t, &*error.message).grow(1.0).w(0.0))
        .child(button(
            t,
            &format!("retry {path}"),
            "Try again",
            Look::Plain,
            move |app, _| app.api.refresh(&path),
        ))
}

pub fn divider(t: &Theme) -> El {
    el().w_full().h(1.0).fill(t.border)
}

const RANGES: [(&str, &str); 6] = [
    ("24h", "24H"),
    ("7d", "7D"),
    ("30d", "30D"),
    ("90d", "90D"),
    ("365d", "1Y"),
    ("all", "All"),
];

/// The period picker of Home and Trends. It changes `app.prefs.range`; build
/// request paths with `app.prefs.range_params()`.
pub fn range_picker(t: &Theme, app: &App) -> El {
    let picked = RANGES
        .iter()
        .position(|r| r.0 == app.prefs.range)
        .unwrap_or(2);
    segmented(t, "range", &RANGES.map(|r| r.1), picked, |app, i, _| {
        app.set_prefs(|p| p.range = RANGES[i].0.into())
    })
}
