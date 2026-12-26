//! The top bar: where the user is, how old the data is, and Rescan.

use std::rc::Rc;

use px_ui::glass::{self, Level};
use px_ui::route::Section;
use px_ui::theme::size;
use px_ui::widgets::{self, Look};
use px_ui::{App, Route, Theme, icons, motion, tabs};
use rune::{Color, El, Tx, el, memo, row, text};

use crate::shell::{EDGE, Engine, Shell};
use crate::{scan, sidebar, updates};

/// The name of a page and the question that it answers.
fn title(route: &Route) -> (&'static str, &'static str) {
    match route.section() {
        Section::Home => ("Home", "Your coding agents at a glance"),
        Section::Work => ("Work", "What did I work on, and how do I hand it over?"),
        Section::Compare => ("Compare models", "Which model is best for my work?"),
        Section::Doctor => ("Doctor", "What keeps going wrong, and how do I fix it?"),
        Section::Trends => ("Trends", "How is my usage changing?"),
        Section::Settings => ("Settings", "Agents, keys and data"),
    }
}

/// `with_tabs`: the bar has room for the tabs of the page.
pub fn view(
    app: &App,
    shell: &Shell,
    t: &Rc<Theme>,
    left: f32,
    narrow: bool,
    with_tabs: bool,
    minute: u64,
) -> El {
    let session = match &app.route {
        Route::Session(id) => Some(px_session::title(app, id).unwrap_or_else(|| id.clone())),
        _ => None,
    };
    let state = if shell.rescanning {
        "Scanning local data…".to_string()
    } else if shell.is_indexing() {
        "Indexing in background…".into()
    } else if app.api.is_updating() {
        "Updating this report…".into()
    } else {
        shell
            .status
            .as_ref()
            .map(|s| s.last_scan())
            .unwrap_or_default()
    };
    let scanning = shell.is_scanning();
    let ready = shell.engine == Engine::Ready;
    let failed = matches!(shell.engine, Engine::Failed(_));
    let dot = match () {
        _ if failed => t.bad,
        _ if scanning || app.api.is_updating() => t.accent,
        _ => t.good,
    };
    let version = (
        &app.route,
        &session,
        &state,
        scanning,
        shell.new_data,
        ready,
        &shell.update,
        (narrow, with_tabs, failed, minute, t.dark, t.glass),
    );
    let bar = memo("topbar", version, || {
        bar(
            t,
            app,
            shell,
            session.as_deref(),
            (&state, dot),
            scanning,
            ready,
            narrow,
            tabs::view(t, &app.route).filter(|_| with_tabs && !failed),
        )
    });
    el().key("topbar-place")
        .pin(Some(left + EDGE), Some(EDGE), Some(EDGE), None)
        .h(44.0)
        .motion(motion::GLIDE)
        .child(bar)
}

#[allow(clippy::too_many_arguments)]
fn bar(
    t: &Theme,
    app: &App,
    shell: &Shell,
    session: Option<&str>,
    (state, dot): (&str, Color),
    scanning: bool,
    ready: bool,
    narrow: bool,
    tabs: Option<El>,
) -> El {
    let mut bar = row()
        .w_full()
        .h_full()
        .pl(if narrow || session.is_some() {
            6.0
        } else {
            16.0
        })
        .pr(6.0)
        .gap(10.0)
        .center_y();
    if narrow {
        bar = bar.child(widgets::icon_button(
            t,
            "menu",
            &icons::MENU,
            "Open navigation",
            |app, _| app.shell_mut::<Shell>().drawer = true,
        ));
    }
    let (name, question) = title(&app.route);
    let mut end = row().gap(10.0).center_y();
    if let Some(session) = session {
        let back = |app: &mut App, _: &mut Tx| {
            if app.can_go_back() {
                app.go_back()
            } else {
                sidebar::open_section(app, Section::Work)
            }
        };
        bar = bar
            .child(widgets::icon_button(t, "back", &icons::BACK, "Back", back).help("Back"))
            .child(
                text("Work")
                    .font(size::BODY)
                    .color(t.muted)
                    .key("crumb")
                    .role("button")
                    .focusable(true)
                    .on_press(|app: &mut App, _: &mut Tx| {
                        sidebar::open_section(app, Section::Work)
                    }),
            )
            .child(text("/").font(size::BODY).color(t.muted).a11y_hidden())
            .child(
                text(session.to_string())
                    .font(size::HEADING)
                    .color(t.text)
                    .truncate()
                    .grow(1.0)
                    .w(0.0),
            );
    } else {
        let name = text(name).font(size::HEADING).color(t.text).role("heading");
        if let Some(tabs) = tabs {
            // Both sides are as wide as the other, so the tabs stand in the middle.
            let side = || row().grow(1.0).w(0.0).gap(10.0).center_y();
            bar = bar.child(side().child(name.truncate())).child(tabs);
            end = side().justify_end();
        } else {
            let question = if narrow { "" } else { question };
            bar = bar.child(name).child(
                text(question)
                    .font(size::SMALL)
                    .color(t.muted)
                    .truncate()
                    .grow(1.0)
                    .w(0.0),
            );
        }
    }
    if !state.is_empty() && !(narrow && session.is_some()) {
        end = end.child(
            row()
                .h(24.0)
                .px(10.0)
                .gap(7.0)
                .center_y()
                .radius(12.0)
                .fill(t.text.alpha(0.05))
                .child(el().size(6.0, 6.0).radius(3.0).fill(dot))
                .child(
                    text(state.to_string())
                        .font(size::CAPTION)
                        .color(t.text_2)
                        .key("scan-state")
                        .live_region(rune::LiveRegion::Polite),
                ),
        );
    }
    if let Some(version) = shell.update.ready.clone() {
        let press = |app: &mut App, _: &mut Tx| updates::ask(app);
        end = end.child(
            small(widgets::button(t, "update", "Update…", Look::Plain, press))
                .help(format!("Palinex {version} is ready")),
        );
    }
    if shell.new_data && !scanning {
        let label = if narrow {
            "Refresh"
        } else {
            "New data · Refresh"
        };
        end = end.child(
            small(widgets::button(
                t,
                "new-data",
                label,
                Look::Plain,
                |app, _| scan::show_new_data(app),
            ))
            .transition(motion::popover()),
        );
    }
    let off = scanning || !ready;
    let label = if scanning { "Scanning…" } else { "Rescan" };
    let ink = if off { t.muted } else { t.text };
    let rescan = row()
        .key("rescan")
        .role("button")
        .label("Rescan local data")
        .focusable(true)
        .h(30.0)
        .px(10.0)
        .gap(7.0)
        .center()
        .radius(9.0)
        .border(1.0, t.border_strong)
        .hover(t.text.alpha(0.07))
        .press_scale(0.97)
        .disabled(off)
        .on_press(scan::rescan)
        .child(icons::icon(&icons::REFRESH, 14.0, ink))
        .child(text(label).font(size::STRONG).color(ink));
    glass::surface(t, Level::Bar, 14.0)
        .key("topbar")
        .role("banner")
        .w_full()
        .h_full()
        .child(bar.child(end.child(rescan)))
}

fn small(button: El) -> El {
    button.h(30.0).px(10.0)
}
