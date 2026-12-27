//! Prices, the look, start at sign-in and removed projects.

use px_ui::app::ThemeChoice;
use px_ui::widgets::{self, Look};
use px_ui::{App, Theme, fmt};
use rune::{El, col, row};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{SettingsState, mono, note, setting, small, state, switch, wrong};

const PRICES: &str = "/api/settings/prices";

#[derive(Deserialize, Default)]
#[serde(default)]
struct Prices {
    auto_update: bool,
    updated_at: Option<String>,
    models: i64,
    unpriced: Vec<String>,
}

pub fn prices(t: &Theme, app: &App, s: &SettingsState) -> El {
    let answer = app.query::<Prices>(PRICES);
    let p = match (&answer.data, &answer.error) {
        (Some(p), _) => p,
        (None, Some(e)) => {
            return widgets::section(t, "Model prices", None).child(widgets::failed(t, e, PRICES));
        }
        (None, None) => return widgets::card_loading(t, 170.0),
    };
    let auto = !p.auto_update;
    let mut card = widgets::section(t, "Model prices", Some(small(t, format!("{} models · updated {}", fmt::number(p.models as f64), p.updated_at.as_deref().map_or("—".into(), fmt::ago)))))
        .child(note(t, "Palinex downloads the public LiteLLM price list once a day. It sends nothing about you or your models."));
    if !p.unpriced.is_empty() {
        card = card.child(note(t, format!("No price: {}", p.unpriced.join(", "))));
    }
    card = card
        .child(setting(
            t,
            "Daily updates",
            "",
            switch(
                t,
                "daily prices",
                "Daily updates",
                p.auto_update,
                move |app, _| save_prices(app, json!({ "auto_update": auto })),
            ),
        ))
        .child(
            row().child(
                widgets::button(
                    t,
                    "update prices",
                    if s.prices_busy {
                        "Updating…"
                    } else {
                        "Update now"
                    },
                    Look::Plain,
                    |app, _| save_prices(app, json!({ "update": true })),
                )
                .disabled(s.prices_busy),
            ),
        );
    if s.prices_error.is_empty() {
        card
    } else {
        card.child(wrong(t, &s.prices_error))
    }
}

fn save_prices(app: &mut App, change: Value) {
    let s = state(app);
    if s.prices_busy {
        return;
    }
    (s.prices_busy, s.prices_error) = (true, String::new());
    app.api.post::<Value>(PRICES, &change, |app, _, answer| {
        state(app).prices_busy = false;
        match answer {
            // New prices change every cost.
            Ok(_) => app.api.refresh("/api/"),
            Err(e) => state(app).prices_error = e.message,
        }
    });
}

/// Written by Home when its suggestions are hidden.
const CARDS_HIDDEN: &str = "next_cards_hidden";

pub fn look(t: &Theme, app: &App) -> El {
    let p = &app.prefs;
    let theme = match p.theme {
        ThemeChoice::System => 0,
        ThemeChoice::Light => 1,
        ThemeChoice::Dark => 2,
    };
    let cards = p.other.get(CARDS_HIDDEN).is_none_or(|v| v != true);
    widgets::section(t, "Appearance", None)
        .child(setting(
            t,
            "Theme",
            "",
            widgets::segmented(
                t,
                "theme",
                &["System", "Light", "Dark"],
                theme,
                |app, i, _| {
                    app.set_prefs(|p| {
                        p.theme = [ThemeChoice::System, ThemeChoice::Light, ThemeChoice::Dark][i]
                    });
                },
            ),
        ))
        .child(setting(
            t,
            "Glass",
            "Panels bend the light of what is behind them. Turn it off on a slow computer.",
            switch(t, "glass", "Glass", p.glass, |app, _| {
                app.set_prefs(|p| p.glass = !p.glass)
            }),
        ))
        .child(setting(
            t,
            "Charts",
            "",
            widgets::segmented(
                t,
                "chart style",
                &["Bars", "Lines"],
                usize::from(p.chart_style == "lines"),
                |app, i, _| {
                    app.set_prefs(|p| p.chart_style = ["bars", "lines"][i].into());
                },
            ),
        ))
        .child(setting(
            t,
            "Guide on Home",
            "",
            switch(t, "guide", "Guide on Home", !p.guide_hidden, |app, _| {
                app.set_prefs(|p| p.guide_hidden = !p.guide_hidden)
            }),
        ))
        .child(setting(
            t,
            "Suggestions on Home",
            "",
            switch(
                t,
                "suggestions",
                "Suggestions on Home",
                cards,
                move |app, _| {
                    app.set_prefs(|p| drop(p.other.insert(CARDS_HIDDEN.into(), cards.into())))
                },
            ),
        ))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Desktop {
    desktop: bool,
    start_at_sign_in: bool,
}

fn not_saved(system: &str, why: &str) -> String {
    format!("{system} did not save the change: {why}")
}

/// Only the desktop app can start with the computer.
pub fn desktop(t: &Theme, app: &App, s: &SettingsState) -> Option<El> {
    let d = app
        .query::<Desktop>("/api/app")
        .data
        .filter(|d| d.desktop)?;
    let on = !d.start_at_sign_in;
    Some(widgets::section(t, fmt::app_name_of(std::env::consts::OS), None)
        .child(note(t, "Palinex stays in the tray when you close the window, and reads new messages while your agents write them."))
        .child(setting(t, "Start at sign-in", "", switch(t, "sign in", "Start at sign-in", d.start_at_sign_in, move |app, _| {
            if std::mem::replace(&mut state(app).sign_in_busy, true) { return; }
            app.api.post::<Value>("/api/app", &json!({ "start_at_sign_in": on }), |app, tx, answer| {
                state(app).sign_in_busy = false;
                app.api.refresh("/api/app");
                if let Err(e) = answer { app.toast(not_saved(fmt::system_name(), &e.message), true, tx); }
            });
        }).opacity(if s.sign_in_busy { 0.5 } else { 1.0 }))))
}

const REMOVED: &str = "/api/removed-projects";

#[derive(Deserialize, Default)]
#[serde(default)]
struct Project {
    root_key: String,
    name: String,
    root_path: String,
    removed_at: String,
}

pub fn removed(t: &Theme, app: &App, s: &SettingsState) -> El {
    let mut card = widgets::section(t, "Removed projects", None)
        .child(note(t, "Projects you removed from the index. Their sessions are hidden until you restore them. Palinex never deletes files from disk or the agents' own logs."));
    let answer = app.query::<Vec<Project>>(REMOVED);
    let list = match (&answer.data, &answer.error) {
        (Some(list), _) => list,
        (None, Some(e)) => return card.child(widgets::failed(t, e, REMOVED)),
        (None, None) => return card.child(small(t, "Loading removed projects…")),
    };
    if list.is_empty() {
        return card.child(small(t, "No projects have been removed."));
    }
    for p in list.iter() {
        let (key, name) = (p.root_key.clone(), p.name.clone());
        card = card.child(widgets::divider(t)).child(
            row()
                .w_full()
                .gap(12.0)
                .center_y()
                .child(
                    col()
                        .grow(1.0)
                        .w(0.0)
                        .gap(3.0)
                        .child(widgets::body(t, p.name.clone()))
                        .child(mono(t, p.root_path.clone())),
                )
                .child(small(t, format!("Removed {}", fmt::ago(&p.removed_at))))
                .child(
                    widgets::button(
                        t,
                        &format!("restore {key}"),
                        "Restore to index",
                        Look::Plain,
                        move |app, _| restore(app, &key, &name),
                    )
                    .disabled(s.restoring),
                ),
        );
    }
    card
}

fn restore(app: &mut App, key: &str, name: &str) {
    state(app).restoring = true;
    let name = name.to_string();
    app.api.post::<Value>(
        format!("{REMOVED}/restore"),
        &json!({ "root_key": key }),
        move |app, tx, answer| {
            state(app).restoring = false;
            match answer {
                Ok(_) => {
                    app.api.refresh("");
                    app.toast(
                        format!("Restored {name}. Run Rescan to index its sessions again."),
                        false,
                        tx,
                    );
                }
                Err(e) => app.toast(
                    format!("Could not restore project: {}", e.message),
                    true,
                    tx,
                ),
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_name_the_system_that_runs() {
        let app = ["windows", "macos", "linux"].map(fmt::app_name_of);
        assert_eq!(app, ["Windows app", "macOS app", "Desktop app"]);
        let error = |os| not_saved(fmt::system_name_of(os), "Access is denied.");
        assert_eq!(
            error("macos"),
            "macOS did not save the change: Access is denied."
        );
        assert_eq!(
            error("linux"),
            "The system did not save the change: Access is denied."
        );
        assert!(error("windows").starts_with("Windows did not"));
    }
}
