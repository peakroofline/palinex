//! The version and its updates. The window fills [`UpdateInfo`] and does the
//! work; this section only shows it and asks.

use px_ui::widgets::{self, Look};
use px_ui::{App, Theme};
use rune::{El, row};

use crate::{Status, mono, note, setting, small, wrong};

#[derive(Clone, Debug, Default, PartialEq)]
pub enum UpdateState {
    /// Nobody asked yet.
    #[default]
    Unknown,
    Checking,
    Current,
    Available { version: String, notes: String },
    /// The part that is loaded, 0 to 1.
    Loading(f32),
    /// Loaded; it starts with the next start of Palinex.
    Ready,
    Failed(String),
}

/// A slot of the app. Without it, this build cannot update itself.
#[derive(Clone, Debug, Default)]
pub struct UpdateInfo {
    pub state: UpdateState,
    /// The user asked to look for a new version. Whoever does it clears this.
    pub check: bool,
    /// The user asked to install. Whoever does it clears this.
    pub install: bool,
}

pub(crate) fn view(t: &Theme, app: &App, status: Option<&Status>) -> El {
    let version = status.map_or("—".into(), |s| format!("v{}", s.version));
    let info = app.slot::<UpdateInfo>();
    let mut card = widgets::section(t, "Application", None).child(setting(t, "Version", "", small(t, version)));
    if let Some(info) = info {
        let (words, error) = words(&info.state);
        let action = match &info.state {
            UpdateState::Available { .. } => widgets::button(t, "install update", "Install", Look::Main, |app, _| app.slot_mut::<UpdateInfo>().install = true).disabled(info.install),
            UpdateState::Ready => widgets::button(t, "install update", "Restart now", Look::Main, |app, _| app.slot_mut::<UpdateInfo>().install = true).disabled(info.install),
            _ => {
                let busy = info.check || matches!(info.state, UpdateState::Checking | UpdateState::Loading(_));
                widgets::button(t, "check update", if busy { "Checking…" } else { "Check for updates" }, Look::Plain, |app, _| app.slot_mut::<UpdateInfo>().check = true).disabled(busy)
            }
        };
        let action = if matches!(info.state, UpdateState::Loading(_)) { row() } else { action };
        card = card.child(setting(t, "Updates", if error { "" } else { &words }, action));
        if error { card = card.child(wrong(t, &words)); }
        if let UpdateState::Available { notes, .. } = &info.state && !notes.is_empty() { card = card.child(note(t, notes.clone())); }
    }
    card.child(widgets::body(t, "Local database")).child(mono(t, status.map_or("—".into(), |s| s.db_path.clone())))
}

/// What the state means, and if it is an error.
fn words(state: &UpdateState) -> (String, bool) {
    match state {
        UpdateState::Unknown => (String::new(), false),
        UpdateState::Checking => ("Looking for a new version…".into(), false),
        UpdateState::Current => ("Palinex is up to date.".into(), false),
        UpdateState::Available { version, .. } => (format!("Version {version} is available."), false),
        UpdateState::Loading(part) => (format!("Downloading… {:.0}%", part.clamp(0.0, 1.0) * 100.0), false),
        UpdateState::Ready => ("The update is ready. It starts with the next start of Palinex.".into(), false),
        UpdateState::Failed(e) => (format!("Could not update: {e}"), true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_strange_share_stays_a_percentage() {
        assert_eq!(words(&UpdateState::Loading(1.7)).0, "Downloading… 100%");
        assert!(words(&UpdateState::Failed("no network".into())).1);
    }
}
