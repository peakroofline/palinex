//! The agents: which ones Palinex reads, and how to remove what it read.

use px_ui::api::encode;
use px_ui::widgets::{self, Look};
use px_ui::{App, Theme, float, fmt};
use rune::{El, col, el, row};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{SettingsState, Status, link, mono, note, small, state, switch};

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct Source {
    name: String,
    display_name: String,
    root_path: String,
    detected: bool,
    enabled: bool,
    sessions: i64,
    last_scanned_at: Option<String>,
}

impl Source {
    fn label(&self) -> &str {
        if self.display_name.is_empty() {
            &self.name
        } else {
            &self.display_name
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Distro {
    name: String,
    running: bool,
}

impl Distro {
    fn state(&self, sources: &[Source]) -> &'static str {
        let folder = format!("/{}/", self.name);
        if self.running {
            "Running. Each scan reads it."
        } else if sources.iter().any(|s| {
            s.root_path
                .lines()
                .any(|p| p.replace('\\', "/").contains(&folder))
        }) {
            "Stopped. Its earlier sessions stay in Palinex."
        } else {
            "Stopped. Not read yet."
        }
    }
}

pub fn view(t: &Theme, st: &Status, s: &SettingsState, page: &mut Vec<El>, layer: &mut Vec<El>) {
    let on = st.sources.iter().filter(|x| x.enabled).count();
    let mut card = widgets::section(
        t,
        "Data sources",
        Some(small(t, format!("{on} of {} on", st.sources.len()))),
    );
    for source in &st.sources {
        card = card.child(widgets::divider(t)).child(line(t, source, s));
    }
    page.push(card.key("sources card"));
    if !st.wsl.is_empty() {
        let mut card = widgets::section(t, "WSL", None).child(note(t, "A scan reads the agents in each WSL system that runs. It does not start a system that is stopped."));
        for d in &st.wsl {
            let name = d.name.clone();
            let mut line = row()
                .w_full()
                .min_h(36.0)
                .gap(12.0)
                .center_y()
                .child(widgets::body(t, d.name.clone()))
                .child(small(t, d.state(&st.sources)).grow(1.0).w(0.0));
            if !d.running {
                line = line.child(
                    widgets::button(
                        t,
                        &format!("start {name}"),
                        "Start and read",
                        Look::Plain,
                        move |app, _| read(app, &name),
                    )
                    .disabled(s.scan_busy),
                );
            }
            card = card.child(line);
        }
        page.push(card.key("wsl card"));
    }
    if let Some(source) = st
        .sources
        .iter()
        .find(|x| Some(&x.name) == s.remove.as_ref())
    {
        let (name, label) = (source.name.clone(), source.label().to_string());
        layer.extend(float::confirm(
            t,
            "remove source",
            &format!("Remove the data of {label}?"),
            vec![widgets::body(t, question(source))],
            ("Remove", Look::Danger),
            !s.source_busy.is_empty(),
            move |app, _| remove(app, &name, &label),
            |app, _| state(app).remove = None,
        ));
    }
}

fn question(s: &Source) -> String {
    format!(
        "Remove {} of {} from Palinex? The agent's own log files stay, so you can index them again later.",
        fmt::count(s.sessions, "session"),
        s.label()
    )
}

fn line(t: &Theme, x: &Source, s: &SettingsState) -> El {
    let busy = !s.source_busy.is_empty();
    let shown = s.paths.contains(&x.name);
    let (path, turn) = (x.name.clone(), x.clone());
    let state_of = if !x.enabled {
        "Off"
    } else if x.detected {
        "Detected"
    } else {
        "Not detected"
    };
    let scanned = if x.detected {
        x.last_scanned_at
            .as_deref()
            .map_or("Never scanned".into(), fmt::ago)
    } else {
        "—".into()
    };
    let name = row()
        .grow(1.0)
        .w(0.0)
        .gap(8.0)
        .center_y()
        .child(widgets::body(t, x.label().to_string()).color(if x.enabled {
            t.text
        } else {
            t.muted
        }))
        .child(link(
            t,
            format!("path {}", x.name),
            if shown { "Hide path" } else { "Show path" },
            move |app, _| {
                let paths = &mut state(app).paths;
                if !paths.remove(&path) {
                    paths.insert(path.clone());
                }
            },
        ));
    let mut line = row().w_full().min_h(30.0).gap(12.0).center_y().child(name);
    if !x.enabled && x.sessions > 0 {
        let name = x.name.clone();
        line = line.child(
            widgets::button(
                t,
                &format!("remove {name}"),
                "Remove data",
                Look::Plain,
                move |app, _| state(app).remove = Some(name.clone()),
            )
            .disabled(busy),
        );
    }
    line = line
        .child(small(t, state_of).w(84.0))
        .child(small(t, scanned).w(96.0))
        .child(
            row()
                .w(84.0)
                .justify_end()
                .child(small(t, fmt::count(x.sessions, "session"))),
        )
        .child(
            switch(
                t,
                &format!("source {}", x.name),
                &format!("Include {} in analysis", x.label()),
                x.enabled,
                move |app, _| set(app, &turn),
            )
            .opacity(if s.source_busy == x.name { 0.5 } else { 1.0 }),
        );
    if shown {
        col()
            .w_full()
            .gap(6.0)
            .child(line)
            .child(mono(t, x.root_path.clone()))
    } else {
        el().w_full().child(line)
    }
}

fn set(app: &mut App, source: &Source) {
    if !state(app).source_busy.is_empty() {
        return;
    }
    state(app).source_busy = source.name.clone();
    let (label, on) = (source.label().to_string(), !source.enabled);
    app.api.post::<Value>(format!("/api/sources/{}/enabled", encode(&source.name)), &json!({ "enabled": on }), move |app, tx, answer| {
        state(app).source_busy.clear();
        match answer {
            Ok(_) => {
                app.api.refresh("");
                app.toast(if on { format!("{label} is on. Rescan to index its newest sessions.") } else { format!("{label} is off. It is hidden from all analysis and will not be scanned.") }, false, tx);
            }
            Err(e) => app.toast(format!("Could not change {label}: {}", e.message), true, tx),
        }
    });
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Removed {
    sessions_removed: i64,
}

fn remove(app: &mut App, name: &str, label: &str) {
    if !state(app).source_busy.is_empty() {
        return;
    }
    state(app).source_busy = name.into();
    let label = label.to_string();
    app.api.delete::<Removed>(
        format!("/api/sources/{}/data", encode(name)),
        move |app, tx, answer| {
            state(app).source_busy.clear();
            match answer {
                Ok(done) => {
                    state(app).remove = None;
                    app.api.refresh("");
                    app.toast(
                        format!(
                            "Removed {} of {label} from Palinex.",
                            fmt::count(done.sessions_removed, "session")
                        ),
                        false,
                        tx,
                    );
                }
                Err(e) => app.toast(
                    format!("Could not remove {label} data: {}", e.message),
                    true,
                    tx,
                ),
            }
        },
    );
}

fn read(app: &mut App, distro: &str) {
    state(app).scan_busy = true;
    app.api.post::<Value>(
        format!("/api/scan?wsl={}", encode(distro)),
        &json!({}),
        |app, tx, answer| {
            state(app).scan_busy = false;
            app.api.refresh("");
            if let Err(e) = answer {
                app.toast(format!("Scan failed: {}", e.message), true, tx);
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_question_names_what_goes_away() {
        let s = Source {
            name: "codex".into(),
            display_name: "Codex CLI".into(),
            sessions: 1,
            ..Default::default()
        };
        assert!(question(&s).starts_with("Remove 1 session of Codex CLI from Palinex?"));
    }

    #[test]
    fn a_stopped_system_that_was_read_keeps_its_sessions() {
        let read = [Source {
            root_path: "C:\\x\nT:\\wsl\\Ubuntu\\home".into(),
            ..Default::default()
        }];
        let d = |running| Distro {
            name: "Ubuntu".into(),
            running,
        };
        assert_eq!(
            d(false).state(&read),
            "Stopped. Its earlier sessions stay in Palinex."
        );
        assert_eq!(d(false).state(&[]), "Stopped. Not read yet.");
        assert_eq!(d(true).state(&[]), "Running. Each scan reads it.");
    }
}
