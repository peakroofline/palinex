//! What the engine reads now, and the Rescan button.

use std::time::Duration;

use px_ui::{ApiError, App, fmt};
use rune::Tx;
use serde::Deserialize;

use crate::shell::Shell;

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Status {
    pub background_scan: Background,
    pub sources: Vec<Source>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Background {
    pub scanning: bool,
    pub first_scan: bool,
    pub last_error: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Source {
    pub name: String,
    pub display_name: String,
    pub sessions: u64,
    pub last_scanned_at: Option<String>,
}

impl Status {
    fn sessions(&self) -> u64 {
        self.sources.iter().map(|s| s.sessions).sum()
    }

    pub fn last_scan(&self) -> String {
        match self
            .sources
            .iter()
            .filter_map(|s| s.last_scanned_at.as_deref())
            .max()
        {
            Some(time) => format!("Last scanned {}", fmt::ago(time)),
            None => "Not scanned yet".into(),
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Summary {
    files_scanned: u64,
    files_skipped: u64,
    sessions_indexed: u64,
    events_indexed: u64,
    errors: Vec<String>,
}

impl Summary {
    fn text(&self) -> String {
        let mut text = format!(
            "Scanned {}, {} unchanged; indexed {}, {}.",
            fmt::count(self.files_scanned as i64, "updated file"),
            fmt::number(self.files_skipped as f64),
            fmt::count(self.sessions_indexed as i64, "session"),
            fmt::count(self.events_indexed as i64, "event"),
        );
        if !self.errors.is_empty() {
            let shown: Vec<_> = self.errors.iter().take(2).map(String::as_str).collect();
            let more = if self.errors.len() > 2 { "…" } else { "" };
            text += &format!(
                " {}: {}{more}",
                fmt::count(self.errors.len() as i64, "source issue"),
                shown.join("; ")
            );
        }
        text
    }
}

/// Read the state of the engine. It asks again only while a scan runs and
/// someone can see the window.
pub fn load_status(app: &mut App, _: &mut Tx) {
    let shell = app.shell_mut::<Shell>();
    shell.status_number += 1;
    let number = shell.status_number;
    if app.api.is_connected() {
        app.api.get("/api/status", move |app, tx, answer| {
            got_status(app, tx, number, answer)
        });
    }
}

fn got_status(app: &mut App, tx: &mut Tx, number: u64, answer: Result<Status, ApiError>) {
    let shell = app.shell_mut::<Shell>();
    if shell.status_number != number {
        return;
    }
    let before = shell.status.take().unwrap_or_default();
    let now = answer.unwrap_or_else(|_| before.clone());
    let (was, is) = (before.background_scan.clone(), now.background_scan.clone());
    let empty = before.sessions() == 0;
    let changed = before != now;
    shell.status = Some(now);
    // `rescan` reports the end of a scan that the user started.
    let ended = was.scanning && !is.scanning && !shell.rescanning;
    if ended && let Some(error) = &is.last_error {
        app.toast(format!("Scan failed: {error}"), true, tx);
    } else if ended && (was.first_scan || empty) {
        // The pages were empty, so nothing can jump.
        show_new_data(app);
    } else if changed {
        app.api.refresh("/api/status");
    }
    if is.scanning && tx.window_visible() {
        let pause = Duration::from_secs(if is.first_scan { 1 } else { 3 });
        app.api.later(pause, move |app, tx| {
            if app.shell_mut::<Shell>().status_number == number {
                load_status(app, tx);
            }
        });
    }
}

pub fn show_new_data(app: &mut App) {
    app.shell_mut::<Shell>().new_data = false;
    app.api.refresh("");
}

pub fn rescan(app: &mut App, _: &mut Tx) {
    if !app.api.is_connected() || app.shell_mut::<Shell>().is_scanning() {
        return;
    }
    let shell = app.shell_mut::<Shell>();
    shell.rescanning = true;
    shell.new_data = false;
    app.api.later(Duration::from_millis(300), load_status);
    app.api
        .post("/api/scan", &(), |app, tx, answer: Result<Summary, _>| {
            match answer {
                Ok(summary) => app.toast(summary.text(), !summary.errors.is_empty(), tx),
                Err(error) => app.toast(format!("Scan failed: {error}"), true, tx),
            }
            show_new_data(app);
            app.shell_mut::<Shell>().rescanning = false;
            load_status(app, tx);
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scan_reports_as_the_dashboard_did() {
        let mut summary = Summary {
            files_scanned: 1,
            files_skipped: 1200,
            sessions_indexed: 2,
            events_indexed: 30,
            errors: vec![],
        };
        assert_eq!(
            summary.text(),
            "Scanned 1 updated file, 1,200 unchanged; indexed 2 sessions, 30 events."
        );
        summary.errors = ["a", "b", "c"].map(String::from).to_vec();
        assert!(summary.text().ends_with(" 3 source issues: a; b…"));
    }
}
