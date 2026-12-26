//! The sidebar: a strip of glass at the left, or a drawer on a narrow window.

use std::rc::Rc;

use px_ui::glass::{self, Level};
use px_ui::route::{CompareTab, DoctorTab, Section};
use px_ui::theme::{digits, size};
use px_ui::{App, Route, Theme, ThemeChoice, icons, motion, widgets};
use rune::{Color, El, Icon, Tx, col, el, memo, row, text};

use crate::palette;
use crate::shell::{EDGE, Shell};

const OPEN: f32 = 208.0;
const PAD: f32 = 8.0;
const ROW: f32 = 32.0;
const STEP: f32 = ROW + 2.0;
/// Where the items start, below the name of the app.
const TOP: f32 = 48.0;

/// Only the icons: the item is as wide as it is high.
pub fn width(collapsed: bool) -> f32 {
    if collapsed { ROW + 2.0 * PAD } else { OPEN }
}

struct Item {
    key: &'static str,
    label: &'static str,
    icon: &'static Icon,
    /// `None` opens the search.
    section: Option<Section>,
}

const fn item(
    key: &'static str,
    label: &'static str,
    icon: &'static Icon,
    section: Option<Section>,
) -> Item {
    Item {
        key,
        label,
        icon,
        section,
    }
}

static ITEMS: [Item; 7] = [
    item("nav:home", "Home", &icons::OVERVIEW, Some(Section::Home)),
    item("nav:work", "Work", &icons::PROJECTS, Some(Section::Work)),
    item("nav:search", "Search", &icons::SEARCH, None),
    item(
        "nav:compare",
        "Compare models",
        &icons::BENCHMARKS,
        Some(Section::Compare),
    ),
    item(
        "nav:doctor",
        "Doctor",
        &icons::DOCTOR,
        Some(Section::Doctor),
    ),
    item(
        "nav:trends",
        "Trends",
        &icons::EVOLUTION,
        Some(Section::Trends),
    ),
    item(
        "nav:settings",
        "Settings",
        &icons::SETTINGS,
        Some(Section::Settings),
    ),
];

/// Settings is below a line.
fn y_of(index: usize) -> f32 {
    TOP + index as f32 * STEP + if index == ITEMS.len() - 1 { 13.0 } else { 0.0 }
}

pub fn open_section(app: &mut App, section: Section) {
    match section {
        // Without the search of the last visit.
        Section::Work => app.go_work(Default::default()),
        Section::Home => app.go(Route::Home),
        Section::Compare => app.go(Route::Compare(CompareTab::default())),
        Section::Doctor => app.go(Route::Doctor(DoctorTab::default())),
        Section::Trends => app.go(Route::Trends),
        Section::Settings => app.go(Route::Settings),
    }
    app.shell_mut::<Shell>().drawer = false;
}

pub fn toggle(app: &mut App) {
    app.set_prefs(|p| p.sidebar_collapsed = !p.sidebar_collapsed);
}

pub fn view(app: &App, shell: &Shell, t: &Rc<Theme>, narrow: bool) -> Vec<El> {
    let section = app.route.section();
    let collapsed = app.prefs.sidebar_collapsed && !narrow;
    let indexing = shell.is_indexing() && !shell.rescanning;
    let problems = px_ui::doctor::count(app);
    let build = |narrow| {
        let version = (
            section, collapsed, narrow, indexing, problems, t.dark, t.glass,
        );
        memo("sidebar", version, || {
            panel(t, section, collapsed, narrow, indexing, problems)
        })
    };
    let place = |panel: El| {
        panel
            .key("sidebar-place")
            .pin(Some(EDGE), Some(EDGE), None, Some(EDGE))
    };
    if !narrow {
        return vec![place(
            el().w(width(collapsed))
                .motion(motion::GLIDE)
                .child(build(false)),
        )];
    }
    if !shell.drawer {
        return Vec::new();
    }
    let close = |app: &mut App, _: &mut Tx| app.shell_mut::<Shell>().drawer = false;
    vec![
        el().key("sidebar-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(t.kit.c.scrim)
            .a11y_hidden(),
        place(
            el().w(OPEN)
                .transition(motion::drawer(-OPEN - EDGE))
                .modal_tx(true, close)
                .child(build(true)),
        ),
    ]
}

fn panel(
    t: &Theme,
    section: Section,
    collapsed: bool,
    narrow: bool,
    indexing: bool,
    problems: usize,
) -> El {
    let marker = ITEMS
        .iter()
        .position(|i| i.section == Some(section))
        .map(|index| {
            el().radius(9.0)
                .fill(t.text.alpha(if t.dark { 0.09 } else { 0.07 }))
                .border(1.0, t.border)
                .key("marker")
                .pin(Some(PAD), Some(y_of(index)), Some(PAD), None)
                .h(ROW)
                .motion(motion::MORPH)
                .child(
                    el().absolute(2.0, (ROW - 14.0) / 2.0 - 1.0)
                        .size(3.0, 14.0)
                        .radius(1.5)
                        .fill(t.accent),
                )
        });
    let items = ITEMS.iter().enumerate().map(|(index, item)| {
        nav(
            t,
            item,
            y_of(index),
            item.section == Some(section),
            collapsed,
            problems,
        )
    });
    let line = el()
        .pin(
            Some(PAD + 4.0),
            Some(y_of(ITEMS.len() - 1) - 8.0),
            Some(PAD + 4.0),
            None,
        )
        .h(1.0)
        .fill(t.border);
    let pane = if narrow {
        glass::surface(t, Level::Bar, 16.0)
    } else {
        glass::docked(t, 16.0)
    };
    pane.key("sidebar")
        .role("navigation")
        .label("Primary")
        .w_full()
        .h_full()
        .clip_rounded(16.0)
        .children(brand(t, collapsed, narrow))
        .children(marker)
        .child(line)
        .children(items)
        .child(footer(t, collapsed, indexing))
}

fn brand(t: &Theme, collapsed: bool, narrow: bool) -> Vec<El> {
    let logo = el()
        .size(22.0, 22.0)
        .radius(6.5)
        .fill(t.accent_solid)
        .center()
        .child(icons::icon(&icons::PALINEX, 15.0, Color::WHITE));
    let name = row()
        .key("brand")
        .role("button")
        .label("Palinex home")
        .focusable(true)
        .absolute(PAD + 6.0, 9.0)
        .h(ROW)
        .gap(9.0)
        .center_y()
        .on_press(|app: &mut App, _: &mut Tx| open_section(app, Section::Home))
        .child(logo)
        .child(text("Palinex").font(size::HEADING).color(t.text));
    let label = if narrow {
        "Close navigation"
    } else if collapsed {
        "Expand sidebar"
    } else {
        "Collapse sidebar"
    };
    let icon = if narrow {
        &icons::CLOSE
    } else {
        &icons::SIDEBAR
    };
    let button = widgets::icon_button(t, "sidebar-toggle", icon, label, move |app, _| {
        if narrow {
            app.shell_mut::<Shell>().drawer = false
        } else {
            toggle(app)
        }
    })
    .help(label);
    let button = if collapsed {
        button.absolute(PAD, 9.0)
    } else {
        button.pin(None, Some(9.0), Some(PAD), None)
    };
    if collapsed {
        vec![button]
    } else {
        vec![name, button]
    }
}

fn nav(
    t: &Theme,
    item: &'static Item,
    y: f32,
    current: bool,
    collapsed: bool,
    problems: usize,
) -> El {
    let ink = if current { t.text } else { t.text_2 };
    let side = match item.key {
        "nav:search" if !collapsed => Some(keycap(
            t,
            if cfg!(target_os = "macos") {
                "⌘K"
            } else {
                "Ctrl K"
            },
        )),
        "nav:doctor" if problems > 0 => Some(badge(t, problems, collapsed)),
        _ => None,
    };
    let help = match item.section {
        None => format!(
            "Search projects, sessions and fixes ({})",
            if cfg!(target_os = "macos") {
                "⌘K"
            } else {
                "Ctrl K"
            }
        ),
        Some(_) => item.label.into(),
    };
    let button = row()
        .key(item.key)
        .role("button")
        .label(item.label)
        .focusable(true)
        .pin(Some(PAD), Some(y), Some(PAD), None)
        .h(ROW)
        .px(8.0)
        .gap(10.0)
        .center_y()
        .radius(9.0)
        .clip_x()
        .hover(t.text.alpha(0.06))
        .on_press(move |app: &mut App, tx: &mut Tx| match item.section {
            Some(section) => open_section(app, section),
            None => palette::open(app, tx),
        })
        .child(icons::icon(item.icon, 16.0, ink));
    let button = if current {
        button.current(rune::Current::Page)
    } else {
        button
    };
    let button = if collapsed {
        button.help(help)
    } else {
        button.child(text(item.label).font(size::BODY).color(ink).grow(1.0))
    };
    let button = if item.section.is_none() && !collapsed {
        button.help("Search projects, sessions and fixes")
    } else {
        button
    };
    match side {
        Some(side) => button.child(side),
        None => button,
    }
}

pub fn keycap(t: &Theme, keys: &str) -> El {
    el().h(20.0)
        .px(6.0)
        .center()
        .radius(5.0)
        .border(1.0, t.border_strong)
        .child(text(keys).font(size::CAPTION).color(t.muted))
}

fn badge(t: &Theme, count: usize, small: bool) -> El {
    if small {
        return el()
            .pin(None, Some(5.0), Some(5.0), None)
            .size(7.0, 7.0)
            .radius(3.5)
            .fill(t.warn);
    }
    let label = if count > 9 {
        "9+".to_string()
    } else {
        count.to_string()
    };
    el().h(18.0)
        .min_w(18.0)
        .px(5.0)
        .center()
        .radius(9.0)
        .fill(t.warn.alpha(0.22))
        .child(text(label).font(digits(size::CAPTION)).color(t.warn))
}

fn footer(t: &Theme, collapsed: bool, indexing: bool) -> El {
    let mut footer = col()
        .key("footer")
        .pin(Some(PAD), None, Some(PAD), Some(PAD))
        .gap(8.0);
    if indexing && !collapsed {
        let line = row()
            .key("indexing")
            .px(8.0)
            .gap(8.0)
            .center_y()
            .transition(motion::row())
            .child(el().size(6.0, 6.0).radius(3.0).fill(t.accent))
            .child(
                text("Indexing in background…")
                    .font(size::CAPTION)
                    .color(t.muted),
            );
        footer = footer.child(line);
    }
    if collapsed {
        let (icon, label, next) = if t.dark {
            (&icons::SUN, "Light theme", ThemeChoice::Light)
        } else {
            (&icons::MOON, "Dark theme", ThemeChoice::Dark)
        };
        return footer.child(
            widgets::icon_button(t, "theme", icon, label, move |app, _| {
                app.set_prefs(|p| p.theme = next)
            })
            .help(label),
        );
    }
    let choice = |key: &'static str, label: &'static str, icon, pick: ThemeChoice, on: bool| {
        let ink = if on { t.text } else { t.muted };
        row()
            .key(key)
            .role("button")
            .label(label)
            .a11y_selected(on)
            .focusable(true)
            .grow(1.0)
            .w(0.0)
            .h(26.0)
            .center()
            .gap(7.0)
            .radius(7.0)
            .fill(if on {
                t.text.alpha(0.12)
            } else {
                Color::TRANSPARENT
            })
            .motion(motion::SNAP)
            .on_press(move |app: &mut App, _: &mut Tx| app.set_prefs(|p| p.theme = pick))
            .child(icons::icon(icon, 14.0, ink))
            .child(text(label).font(size::SMALL).color(ink))
    };
    footer.child(
        row()
            .w_full()
            .padding(3.0)
            .gap(2.0)
            .radius(10.0)
            .fill(t.text.alpha(0.05))
            .child(choice(
                "theme-light",
                "Light",
                &icons::SUN,
                ThemeChoice::Light,
                !t.dark,
            ))
            .child(choice(
                "theme-dark",
                "Dark",
                &icons::MOON,
                ThemeChoice::Dark,
                t.dark,
            )),
    )
}
