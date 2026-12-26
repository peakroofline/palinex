//! Settings: the agents that Palinex reads, keys, prices, the look, removed
//! projects and updates.

mod application;
mod keys;
mod quality;
mod sources;
mod updates;

use std::collections::HashSet;

use px_ui::theme::size;
use px_ui::widgets;
use px_ui::{App, Screen, Theme};
use rune::{Cx, El, Tx, col, row, text};
use rune_kit::Switch;
use serde::Deserialize;

pub use keys::forget_keys;
pub use updates::{UpdateInfo, UpdateState, updates_by_itself};

/// What the screen remembers while the app runs.
#[derive(Default)]
pub struct SettingsState {
    /// Sources that show where they read.
    pub paths: HashSet<String>,
    source_busy: String,
    /// The source whose data the user may remove, while the question is open.
    pub remove: Option<String>,
    scan_busy: bool,
    fireworks: keys::Fireworks,
    openrouter: keys::OpenRouter,
    prices_busy: bool,
    prices_error: String,
    pub quality: bool,
    relinking: bool,
    sign_in_busy: bool,
    restoring: bool,
}

fn state(app: &mut App) -> &mut SettingsState {
    app.slot_mut()
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Status {
    version: String,
    db_path: String,
    sources: Vec<sources::Source>,
    wsl: Vec<sources::Distro>,
}

pub fn view(app: &App, cx: &mut Cx<App>) -> Screen {
    let t = &*Theme::of(app, cx);
    let none = SettingsState::default();
    let s = app.slot::<SettingsState>().unwrap_or(&none);
    let status = app.query::<Status>("/api/status");
    let mut layer = Vec::new();
    let mut page = Vec::new();
    match (&status.data, &status.error) {
        (Some(st), _) => sources::view(t, st, s, &mut page, &mut layer),
        (None, Some(error)) => page.push(widgets::failed(t, error, "/api/status").key("failed")),
        (None, None) => page.push(widgets::card_loading(t, 540.0).key("loading")),
    }
    page.push(keys::fireworks(t, app, s).key("fireworks card"));
    page.push(keys::openrouter(t, app, s).key("openrouter card"));
    page.push(application::prices(t, app, s).key("prices card"));
    page.push(application::look(t, app).key("look card"));
    page.extend(application::desktop(t, app, s).map(|c| c.key("desktop card")));
    page.push(application::removed(t, app, s).key("removed card"));
    page.push(quality::view(t, app, s).key("quality card"));
    page.push(updates::view(t, app, status.data.as_deref()).key("updates card"));
    Screen {
        body: widgets::page(t, "settings", page),
        layer,
    }
}

fn small(t: &Theme, s: impl Into<String>) -> El {
    text(s.into()).font(size::SMALL).color(t.muted)
}

fn note(t: &Theme, s: impl Into<String>) -> El {
    small(t, s).wrap().w_full()
}

fn mono(t: &Theme, s: impl Into<String>) -> El {
    text(s.into())
        .font(size::SMALL.mono())
        .color(t.text_2)
        .wrap()
        .w_full()
        .selectable(true)
}

/// An error under the control that caused it.
fn wrong(t: &Theme, s: &str) -> El {
    text(s.to_string())
        .font(size::SMALL)
        .color(t.bad)
        .wrap()
        .w_full()
        .role("alert")
}

fn link(t: &Theme, key: String, label: &str, press: impl Fn(&mut App, &mut Tx) + 'static) -> El {
    row()
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .px(4.0)
        .radius(5.0)
        .hover(t.accent_soft)
        .on_press(press)
        .child(text(label).font(size::SMALL).color(t.accent))
}

/// A setting with its name and a line of help on the left, its control on the right.
fn setting(t: &Theme, name: &str, help: &str, control: El) -> El {
    let mut words = col()
        .grow(1.0)
        .w(0.0)
        .gap(2.0)
        .child(widgets::body(t, name.to_string()));
    if !help.is_empty() {
        words = words.child(note(t, help));
    }
    row()
        .w_full()
        .min_h(36.0)
        .gap(16.0)
        .center_y()
        .child(words)
        .child(control)
}

fn switch(
    t: &Theme,
    key: &str,
    name: &str,
    on: bool,
    turn: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    Switch::new(on)
        .key(key)
        .label(name)
        .hide_label()
        .flat()
        .on_toggle_tx(turn)
        .build(&t.kit)
}
