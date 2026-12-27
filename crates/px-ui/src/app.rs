//! The state of the window. Each screen keeps its own state in a slot, so the
//! screens compile alone: `app.slot::<HomeState>()`.

use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use rune::Tx;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::api::{Api, Query};
use crate::route::{Route, WorkFilter, WorkTab};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeChoice {
    System,
    Light,
    #[default]
    Dark,
}

/// Saved between starts, as the dashboard saves them in the browser.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    pub theme: ThemeChoice,
    /// Refracting glass. Off draws plain translucent panels.
    pub glass: bool,
    pub sidebar_collapsed: bool,
    /// `24h`, `7d`, `30d`, `90d`, `365d`, `all` or `custom`.
    pub range: String,
    pub custom_range: Option<(String, String)>,
    /// `bars` or `lines`.
    pub chart_style: String,
    pub guide_hidden: bool,
    /// Anything else a screen remembers, by its own key.
    pub other: HashMap<String, serde_json::Value>,
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            theme: ThemeChoice::Dark,
            glass: true,
            sidebar_collapsed: false,
            range: "all".into(),
            custom_range: None,
            chart_style: "bars".into(),
            guide_hidden: false,
            other: HashMap::new(),
        }
    }
}

impl Prefs {
    /// `range=30d`, or `range=custom&from=..&to=..`, for the analytics routes.
    pub fn range_params(&self) -> String {
        match (&*self.range, &self.custom_range) {
            ("custom", Some((from, to))) => format!("range=custom&from={from}&to={to}"),
            (range, _) => format!("range={range}"),
        }
    }
}

/// A short message at the bottom of the window.
#[derive(Clone, Debug, PartialEq)]
pub struct Toast {
    pub id: u64,
    pub text: String,
    pub bad: bool,
}

pub struct App {
    pub api: Api,
    pub route: Route,
    back: Vec<Route>,
    pub prefs: Prefs,
    prefs_file: Option<PathBuf>,
    pub toasts: Vec<Toast>,
    next_toast: u64,
    slots: HashMap<TypeId, Box<dyn Any>>,
    changes: u64,
    /// When the user came to this page.
    arrived: Instant,
    /// Seconds since the window opened.
    pub clock: f64,
    next_cleanup: f64,
}

impl App {
    pub fn new(api: Api, prefs: Prefs, prefs_file: Option<PathBuf>) -> Self {
        Self {
            api,
            route: Route::Home,
            back: Vec::new(),
            prefs,
            prefs_file,
            toasts: Vec::new(),
            next_toast: 1,
            slots: HashMap::new(),
            changes: 0,
            arrived: Instant::now(),
            clock: 0.0,
            next_cleanup: 120.0,
        }
    }

    /// Ask for a path. Call it in the view on every build; the answer is
    /// cached and loads again after `api.refresh`.
    pub fn query<T: DeserializeOwned + Send + 'static>(&self, path: &str) -> Query<T> {
        self.api.query(path)
    }

    /// The state of one screen, or `None` before its first change. Views read
    /// it as `app.slot::<T>().unwrap_or(&default)`.
    pub fn slot<T: 'static>(&self) -> Option<&T> {
        self.slots.get(&TypeId::of::<T>())?.downcast_ref()
    }

    pub fn slot_mut<T: Default + 'static>(&mut self) -> &mut T {
        self.changes += 1;
        self.shell_mut()
    }

    /// As `slot_mut`, for state that no page shows, such as the search palette.
    /// It does not count in `revision`.
    pub fn shell_mut<T: Default + 'static>(&mut self) -> &mut T {
        let slot = self
            .slots
            .entry(TypeId::of::<T>())
            .or_insert_with(|| Box::<T>::default());
        slot.downcast_mut()
            .expect("a slot holds the type of its key")
    }

    /// Grows with everything a page can show: its slots, the route, the saved
    /// choices and the data. The shell keeps a page while this stays the same,
    /// so a screen must keep all of its state in slots.
    pub fn revision(&self) -> u64 {
        self.changes + self.api.revision()
    }

    fn arrive(&mut self) {
        self.changes += 1;
        self.arrived = Instant::now();
    }

    pub fn go(&mut self, route: Route) {
        if self.route != route {
            let old = std::mem::replace(&mut self.route, route);
            self.back.push(old);
            let extra = self.back.len().saturating_sub(50);
            self.back.drain(..extra);
            self.arrive();
        }
    }

    /// Open the list of all work with a search.
    pub fn go_work(&mut self, filter: WorkFilter) {
        *self.slot_mut::<WorkFilter>() = filter;
        self.go(Route::Work {
            project: None,
            tab: WorkTab::Overview,
        });
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn go_back(&mut self) {
        if let Some(route) = self.back.pop() {
            self.route = route;
            self.arrive();
        }
    }

    pub fn toast(&mut self, text: impl Into<String>, bad: bool, tx: &mut Tx) {
        let id = self.next_toast;
        self.next_toast += 1;
        let text = text.into();
        tx.announce(
            text.clone(),
            if bad {
                rune::LiveRegion::Assertive
            } else {
                rune::LiveRegion::Polite
            },
        );
        self.toasts.push(Toast { id, text, bad });
        let time = Duration::from_secs(if bad { 7 } else { 4 });
        self.api
            .later(time, move |app, _| app.toasts.retain(|t| t.id != id));
    }

    /// Change what is saved between starts.
    pub fn set_prefs(&mut self, change: impl FnOnce(&mut Prefs)) {
        let before = self.prefs.clone();
        change(&mut self.prefs);
        self.changes += 1;
        let Some(file) = self.prefs_file.clone().filter(|_| before != self.prefs) else {
            return;
        };
        let text = serde_json::to_string_pretty(&self.prefs).unwrap_or_default();
        let _ = rune::task::spawn("save", move || drop(std::fs::write(file, text)));
    }

    /// For `AppSpec::poll`. True when a view must build again.
    pub fn poll(&mut self, clock: f64, tx: &mut Tx) -> bool {
        self.clock = clock;
        let updates = self.api.mailbox.take();
        let changed = !updates.is_empty();
        for update in updates {
            update(self, tx);
        }
        if clock > self.next_cleanup {
            self.next_cleanup = clock + 120.0;
            self.api
                .forget_unused(Duration::from_secs(600), self.arrived);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_revision_grows_with_what_a_page_shows_and_not_with_the_shell() {
        let mut app = App::new(Api::waiting(), Prefs::default(), None);
        let start = app.revision();
        app.shell_mut::<String>().push('a');
        app.toast("Saved", false, &mut Tx::default());
        assert_eq!(app.revision(), start);
        let changes: [fn(&mut App); 5] = [
            |app| app.slot_mut::<String>().push('b'),
            |app| app.go(Route::Trends),
            |app| app.go_back(),
            |app| app.set_prefs(|p| p.glass = false),
            |app| app.api.refresh(""),
        ];
        for change in changes {
            let before = app.revision();
            change(&mut app);
            assert!(app.revision() > before);
        }
        assert_eq!(app.slot::<String>().map(String::as_str), Some("ab"));
        assert_eq!(app.route, Route::Home);
    }

    #[test]
    fn another_page_opens_work_with_a_search() {
        let mut app = App::new(Api::waiting(), Prefs::default(), None);
        let filter = WorkFilter {
            q: "login".into(),
            agent: Some("pi".into()),
            ..Default::default()
        };
        app.go_work(filter.clone());
        assert_eq!(
            app.route,
            Route::Work {
                project: None,
                tab: WorkTab::Overview
            }
        );
        assert_eq!(app.slot::<WorkFilter>(), Some(&filter));
    }
}
