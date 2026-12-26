//! What this page remembers. The search itself is in the slot `WorkFilter`.

use std::collections::HashSet;
use std::time::Duration;

use px_ui::{App, Route, WorkFilter};
use rune::{TextEdit, Tx};
use serde::Deserialize;

use crate::{context, handoff, sessions};

#[derive(Default)]
pub struct Work {
    pub text: TextEdit,
    pub from: TextEdit,
    pub to: TextEdit,
    /// The filter that the three fields show.
    pub applied: WorkFilter,
    run: u64,
    pub menu: Option<&'static str>,
    pub sort_by_name: bool,
    pub sort_up: bool,
    /// Lists that show all their items.
    pub open: HashSet<&'static str>,
    pub remove: Option<Remove>,
    pub handoff: handoff::Handoff,
    pub context: context::Context,
    pub sessions: sessions::Sessions,
}

pub struct Remove {
    pub project: Project,
    pub busy: bool,
    pub error: Option<String>,
}

#[derive(Clone, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Project {
    pub id: i64,
    pub name: String,
    pub root_path: Option<String>,
    pub sessions: i64,
    pub total_tokens: f64,
    pub last_active: Option<String>,
    pub primary_language: Option<String>,
}

/// The parts of `/api/status` that this page reads.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Status {
    sources: Vec<Source>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Source {
    name: String,
    display_name: String,
}

impl Status {
    pub fn label(&self, source: &str) -> String {
        self.sources
            .iter()
            .find(|s| s.name == source && !s.display_name.is_empty())
            .map_or_else(|| source.to_string(), |s| s.display_name.clone())
    }
}

pub fn work(app: &mut App) -> &mut Work {
    app.slot_mut::<Work>()
}

pub fn status(app: &App) -> std::rc::Rc<Status> {
    app.query::<Status>("/api/status").data.unwrap_or_default()
}

/// A whole date, or nothing.
pub fn date(words: &str) -> Option<String> {
    chrono::NaiveDate::parse_from_str(words.trim(), "%Y-%m-%d")
        .ok()
        .map(|d| d.to_string())
}

/// Another page opened Work with a search: the fields show it.
pub fn take_filter(app: &mut App) {
    let filter = app.slot::<WorkFilter>().cloned().unwrap_or_default();
    let w = work(app);
    if w.applied == filter {
        return;
    }
    w.run += 1;
    for (edit, value) in [
        (&mut w.text, filter.q.clone()),
        (&mut w.from, filter.from.clone().unwrap_or_default()),
        (&mut w.to, filter.to.clone().unwrap_or_default()),
    ] {
        if edit.text.trim() != value {
            *edit = TextEdit::new(value);
        }
    }
    w.applied = filter;
}

fn set(app: &mut App, change: impl FnOnce(&mut WorkFilter)) {
    let mut filter = app.slot::<WorkFilter>().cloned().unwrap_or_default();
    change(&mut filter);
    if app.slot::<WorkFilter>() == Some(&filter) {
        return;
    }
    work(app).applied = filter.clone();
    *app.slot_mut::<WorkFilter>() = filter;
}

/// The search starts after a pause, so typing never waits for it.
pub fn typed(app: &mut App, _: &mut Tx) {
    let w = work(app);
    w.run += 1;
    let run = w.run;
    app.api.later(Duration::from_millis(250), move |app, _| {
        if work(app).run == run {
            search_now(app)
        }
    });
}

pub fn search_now(app: &mut App) {
    let w = work(app);
    w.run += 1;
    let (q, from, to) = (
        w.text.text.trim().to_string(),
        date(&w.from.text),
        date(&w.to.text),
    );
    set(app, |f| {
        f.q = q;
        f.from = from;
        f.to = to;
    });
}

pub fn pick(app: &mut App, change: impl FnOnce(&mut WorkFilter)) {
    search_now(app);
    set(app, change);
}

pub fn clear(app: &mut App, keep_words: bool) {
    let q = if keep_words {
        work(app).text.text.trim().to_string()
    } else {
        String::new()
    };
    let w = work(app);
    w.from = TextEdit::default();
    w.to = TextEdit::default();
    if !keep_words {
        w.text = TextEdit::default();
    }
    w.run += 1;
    set(app, |f| {
        *f = WorkFilter {
            q,
            ..WorkFilter::default()
        }
    });
}

pub fn open_project(app: &mut App, id: i64) {
    clear(app, false);
    app.go(Route::project(id));
}

pub fn remove(app: &mut App) {
    let Some(r) = work(app).remove.as_mut().filter(|r| !r.busy) else {
        return;
    };
    r.busy = true;
    r.error = None;
    let (id, name) = (r.project.id, r.project.name.clone());
    #[derive(Deserialize)]
    struct Removed {
        #[serde(default)]
        sessions_removed: i64,
    }
    app.api.post::<Removed>(
        format!("/api/projects/{id}/remove"),
        &serde_json::json!({}),
        move |app, tx, answer| match answer {
            Ok(done) => {
                work(app).remove = None;
                app.api.refresh("");
                app.toast(
                    format!(
                        "Removed {name} from the index ({}). Files on disk were not touched.",
                        px_ui::fmt::count(done.sessions_removed, "session")
                    ),
                    false,
                    tx,
                );
                if matches!(app.route, Route::Work { project: Some(p), .. } if p == id) {
                    app.go(Route::Work {
                        project: None,
                        tab: Default::default(),
                    });
                }
            }
            Err(e) => {
                if let Some(r) = &mut work(app).remove {
                    r.busy = false;
                    r.error = Some(format!("Could not remove project: {}", e.message));
                }
            }
        },
    );
}
