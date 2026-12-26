//! The search over projects, fixes and sessions. The keyboard comes first.

use std::rc::Rc;
use std::time::Duration;

use px_ui::data::Project;
use px_ui::glass::{self, Level};
use px_ui::route::SessionJump;
use px_ui::theme::size;
use px_ui::widgets::{self, Look};
use px_ui::{ApiError, App, Route, Theme, WorkFilter, api, fmt, icons, logos, motion};
use rune::{El, Key, KeyEvent, ScrollSpec, Span, TextEdit, Tx, col, el, row, text, text_input};
use serde::Deserialize;

use crate::bench;
use crate::shell::Shell;
use crate::sidebar::keycap;

const HINT: &str = "Search projects, sessions and fixes…";
const WIDTH: f32 = 640.0;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Fix {
    snippet: Option<String>,
    command: Option<String>,
    classification: Option<String>,
    project_name: Option<String>,
    session_id: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Hit {
    session_id: String,
    session_title: Option<String>,
    source_name: String,
    project_name: Option<String>,
    primary_model: Option<String>,
    snippet: Option<String>,
    seq: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct Found {
    projects: Vec<Project>,
    fixes: Vec<Fix>,
    sessions: Vec<Hit>,
}

#[derive(Clone, Debug, Default, PartialEq)]
enum State {
    #[default]
    Initial,
    Searching,
    Done,
    Failed(String),
}

/// What Enter or a press opens.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    Project(i64),
    /// The session that a fix comes from, when it is known.
    Fix(Option<String>),
    Session(String, Option<i64>),
}

#[derive(Default)]
pub struct Palette {
    open: bool,
    field: TextEdit,
    state: State,
    /// Every project, for matches at the first letter.
    all: Vec<Project>,
    projects: Vec<Project>,
    fixes: Vec<Fix>,
    sessions: Vec<Hit>,
    /// The place in `targets`.
    picked: usize,
    /// Only the answer to the last question counts.
    number: u64,
    /// What the shown results are for.
    asked: String,
}

impl Palette {
    /// All that the list shows, from top to bottom.
    fn targets(&self) -> Vec<Target> {
        let projects = self.projects.iter().map(|p| Target::Project(p.id));
        let fixes = self.fixes.iter().map(|f| Target::Fix(f.session_id.clone()));
        let sessions = self
            .sessions
            .iter()
            // The sessions of the last search are hidden until the new ones come.
            .filter(|_| self.state == State::Done)
            .map(|h| Target::Session(h.session_id.clone(), h.seq));
        projects.chain(fixes).chain(sessions).collect()
    }
}

pub fn open(app: &mut App, tx: &mut Tx) {
    app.shell_mut::<Shell>().drawer = false;
    let palette = app.shell_mut::<Palette>();
    *palette = Palette {
        open: true,
        number: palette.number + 1,
        all: std::mem::take(&mut palette.all),
        ..Default::default()
    };
    tx.focus_when_shown("palette-input", false);
    if app.api.is_connected() {
        app.api.get(
            "/api/projects",
            |app, _, answer: Result<Vec<Project>, ApiError>| {
                if let Ok(all) = answer {
                    app.shell_mut::<Palette>().all = all
                }
            },
        );
    }
}

pub fn close(app: &mut App, _: &mut Tx) {
    let palette = app.shell_mut::<Palette>();
    palette.open = false;
    palette.number += 1;
}

/// The results are those of the text in the field.
pub fn is_settled(app: &mut App) -> bool {
    let palette = app.shell_mut::<Palette>();
    matches!(palette.state, State::Done | State::Failed(_))
        && palette.asked == palette.field.text.trim()
}

fn matching(all: &[Project], query: &str) -> Vec<Project> {
    let query = query.to_lowercase();
    let words: Vec<_> = query.split_whitespace().collect();
    if words.is_empty() {
        return Vec::new();
    }
    let fits = |p: &&Project| {
        let more = [&p.root_path, &p.primary_language].map(|s| s.as_deref().unwrap_or(""));
        let place = [&p.name, more[0], more[1]].join(" ").to_lowercase();
        words.iter().all(|word| place.contains(word))
    };
    all.iter().filter(fits).take(6).cloned().collect()
}

fn changed(app: &mut App, _: &mut Tx) {
    let palette = app.shell_mut::<Palette>();
    palette.number += 1;
    palette.picked = 0;
    palette.fixes.clear();
    palette.projects = matching(&palette.all, &palette.field.text);
    if palette.field.text.trim().is_empty() {
        palette.sessions.clear();
        palette.state = State::Initial;
        return;
    }
    palette.state = State::Searching;
    let number = palette.number;
    app.api.later(Duration::from_millis(220), move |app, _| {
        search(app, number)
    });
}

fn search(app: &mut App, number: u64) {
    let palette = app.shell_mut::<Palette>();
    if palette.number != number {
        return;
    }
    palette.state = State::Searching;
    let query = palette.field.text.trim().to_string();
    let path = format!("/api/work/search?q={}&limit=20", api::encode(&query));
    app.api
        .get(path, move |app, _, answer: Result<Found, ApiError>| {
            let palette = app.shell_mut::<Palette>();
            if palette.number != number {
                return;
            }
            palette.asked = query;
            // Projects show before the answer, so the user can be further down.
            let picked = palette.targets().get(palette.picked).cloned();
            let moved = palette.picked > 0;
            match answer {
                Ok(found) => {
                    if !found.projects.is_empty() {
                        palette.projects = found.projects
                    }
                    palette.fixes = found.fixes;
                    palette.sessions = found.sessions;
                    palette.state = State::Done;
                }
                Err(error) => palette.state = State::Failed(format!("Search failed: {error}")),
            }
            palette.picked = picked
                .filter(|_| moved)
                .and_then(|old| palette.targets().iter().position(|t| *t == old))
                .unwrap_or(0);
        });
}

fn show_all(app: &mut App, tx: &mut Tx) {
    let q = app.shell_mut::<Palette>().field.text.trim().to_string();
    close(app, tx);
    app.go_work(WorkFilter {
        q,
        ..Default::default()
    });
}

fn open_session(app: &mut App, tx: &mut Tx, id: String, seq: Option<i64>) {
    close(app, tx);
    app.slot_mut::<SessionJump>().0 = seq;
    app.go(Route::Session(id));
}

fn open_target(app: &mut App, tx: &mut Tx, target: Target) {
    match target {
        Target::Project(id) => {
            close(app, tx);
            app.go(Route::project(id));
        }
        Target::Fix(Some(id)) => open_session(app, tx, id, None),
        Target::Fix(None) => show_all(app, tx),
        Target::Session(id, seq) => open_session(app, tx, id, seq),
    }
}

fn on_key(app: &mut App, key: &KeyEvent, tx: &mut Tx) -> bool {
    let palette = app.shell_mut::<Palette>();
    let mut targets = palette.targets();
    let count = targets.len();
    match key.key {
        Key::Up | Key::Down if count > 0 => {
            palette.picked =
                (palette.picked + if key.key == Key::Down { 1 } else { count - 1 }) % count;
            tx.scroll_into_view(format!("palette-item {}", palette.picked));
        }
        Key::Up | Key::Down => {}
        Key::Enter if palette.picked < count => {
            let target = targets.swap_remove(palette.picked);
            open_target(app, tx, target)
        }
        Key::Enter if !palette.field.text.trim().is_empty() => show_all(app, tx),
        Key::Enter => {}
        Key::Escape => close(app, tx),
        _ => {
            if bench::is_on() {
                bench::typed()
            }
            return false;
        }
    }
    true
}

pub fn view(app: &App, t: &Rc<Theme>) -> Vec<El> {
    let Some(palette) = app.slot::<Palette>().filter(|p| p.open) else {
        return Vec::new();
    };
    let mut head = row()
        .w_full()
        .h(46.0)
        .pl(14.0)
        .pr(10.0)
        .gap(10.0)
        .center_y()
        .child(icons::icon(&icons::SEARCH, 16.0, t.muted))
        .child(
            text_input(&palette.field, size::HEADING)
                .key("palette-input")
                .label("Search projects, sessions and fixes")
                .single_line()
                .grow(1.0)
                .w(0.0)
                .color(t.text)
                .placeholder(HINT, t.muted)
                .on_edit(|app: &mut App| &mut app.shell_mut::<Palette>().field)
                .on_input_key(on_key)
                .on_input_change(changed),
        );
    if !palette.field.text.is_empty() {
        head = head.child(
            widgets::icon_button(
                t,
                "palette-clear",
                &icons::CLOSE,
                "Clear search",
                |app, tx| {
                    app.shell_mut::<Palette>().field = TextEdit::new("");
                    changed(app, tx);
                    tx.focus("palette-input", false);
                },
            )
            .size(26.0, 26.0),
        );
    }
    let foot = row()
        .w_full()
        .h(38.0)
        .px(14.0)
        .center_y()
        .child(
            text("↑↓ navigate · Enter open · Esc close")
                .font(size::SMALL)
                .color(t.muted)
                .grow(1.0),
        )
        .child(
            text("Show all results")
                .font(size::SMALL)
                .color(t.accent)
                .key("palette-all")
                .role("button")
                .focusable(true)
                .on_press(show_all),
        );
    let body = col()
        .key("palette-body")
        .w_full()
        .min_h(0.0)
        .max_h(440.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .child(results(t, palette, |source| agent_name(app, source)));
    let panel = glass::surface(t, Level::Floating, 16.0)
        .key("palette")
        .role("dialog")
        .label("Search projects, sessions and fixes")
        .w_frac(0.94)
        .max_w(WIDTH)
        .max_h_frac(0.72)
        .clip_rounded(16.0)
        .transition(motion::popover())
        .modal_tx(true, close)
        .child(
            col()
                .w_full()
                .max_h_full()
                .child(head.child(keycap(t, "Esc")))
                .child(widgets::divider(t))
                .child(body)
                .child(widgets::divider(t))
                .child(foot),
        );
    vec![
        el().key("palette-scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(t.kit.c.scrim)
            .a11y_hidden(),
        col()
            .key("palette-layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .pt(98.0)
            .items_center()
            .child(panel),
    ]
}

fn results(t: &Theme, palette: &Palette, agent: impl Fn(&str) -> String) -> El {
    let note = |s: String| {
        Some(
            el().w_full()
                .px(8.0)
                .py(10.0)
                .child(text(s).font(size::BODY).color(t.muted).wrap()),
        )
    };
    let targets = palette.targets();
    // Each part of the list goes on with the number where the last one ended.
    let item = |i: usize, icon: El, name: &str, meta: String| {
        let target = targets[i].clone();
        entry(t, i, icon, name, meta, palette.picked == i)
            .on_hover(move |app: &mut App| app.shell_mut::<Palette>().picked = i)
            .on_press(move |app: &mut App, tx: &mut Tx| open_target(app, tx, target.clone()))
    };
    let head = |words: &str| {
        row()
            .w_full()
            .px(10.0)
            .pt(8.0)
            .pb(3.0)
            .child(widgets::eyebrow(t, words))
    };
    let mut list = col().w_full().padding(6.0).gap(2.0);
    if !palette.projects.is_empty() {
        list = list.child(head("Projects"));
    }
    list = list.children(palette.projects.iter().enumerate().map(|(i, p)| {
        let meta = format!(
            "{} · {}",
            p.root_path.as_deref().unwrap_or(""),
            fmt::count(p.sessions, "session")
        );
        let icon = icons::icon(&icons::PROJECTS, 16.0, t.muted);
        item(i, icon, &p.name, meta)
    }));
    let state = match &palette.state {
        State::Initial => note("Type to search projects, sessions and fixes.".into()),
        State::Searching => note("Searching…".into()),
        State::Failed(error) => Some(
            row()
                .w_full()
                .px(8.0)
                .py(6.0)
                .gap(10.0)
                .center_y()
                .child(
                    text(error.clone())
                        .font(size::BODY)
                        .color(t.bad)
                        .wrap()
                        .grow(1.0)
                        .w(0.0),
                )
                .child(widgets::button(
                    t,
                    "palette-retry",
                    "Retry",
                    Look::Plain,
                    |app, _| {
                        let number = app.shell_mut::<Palette>().number;
                        search(app, number)
                    },
                )),
        ),
        State::Done
            if palette.projects.is_empty()
                && palette.fixes.is_empty()
                && palette.sessions.is_empty() =>
        {
            note(format!("No results for \"{}\".", palette.asked))
        }
        State::Done => None,
    };
    list = list.children(state);
    if !palette.fixes.is_empty() {
        list = list.child(head("Known fixes"));
    }
    let before = palette.projects.len();
    list = list.children(palette.fixes.iter().enumerate().map(|(i, fix)| {
        let name = [&fix.snippet, &fix.command]
            .into_iter()
            .flatten()
            .find(|s| !s.is_empty())
            .map_or("Known fix", String::as_str);
        let meta = format!(
            "{} · {}",
            fix.classification
                .as_deref()
                .unwrap_or("")
                .replace('_', " "),
            fix.project_name.as_deref().unwrap_or("all projects")
        );
        let icon = icons::icon(&icons::DOCTOR, 16.0, t.warn);
        item(before + i, icon, &marked(name).0, meta)
    }));
    if palette.state != State::Done || palette.sessions.is_empty() {
        return list;
    }
    let before = before + palette.fixes.len();
    list = list.child(head("Sessions"));
    list.children(palette.sessions.iter().enumerate().map(|(i, hit)| {
        let name = hit
            .session_title
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or(&hit.session_id);
        let agent = agent(&hit.source_name);
        let icon = logos::agent(t, &hit.source_name, &agent, 16.0);
        let meta: Vec<_> = [
            Some(agent),
            hit.project_name.clone(),
            hit.primary_model.clone(),
        ]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect();
        let mut line = item(before + i, icon, name, meta.join(" · "));
        if let Some(snippet) = hit.snippet.as_deref().filter(|s| !s.trim().is_empty()) {
            let (plain, marks) = marked(snippet);
            let spans: Vec<Span> = marks
                .into_iter()
                .map(|(a, b)| Span::new(a, b).color(t.text).weight(650.0))
                .collect();
            line = line.child(
                text(plain)
                    .font(size::SMALL)
                    .color(t.muted)
                    .spans(spans)
                    .max_lines(2)
                    .w_full()
                    .pl(26.0),
            );
        }
        line
    }))
}

fn agent_name(app: &App, source: &str) -> String {
    let status = app.slot::<Shell>().and_then(|s| s.status.as_ref());
    let known = status.and_then(|s| s.sources.iter().find(|s| s.name == source));
    known
        .map(|s| s.display_name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| source.into())
}

fn entry(t: &Theme, i: usize, icon: El, name: &str, meta: String, picked: bool) -> El {
    col()
        .key(format!("palette-item {i}"))
        .role("option")
        .a11y_selected(picked)
        .w_full()
        .px(10.0)
        .py(7.0)
        .gap(3.0)
        .radius(9.0)
        .hover(t.text.alpha(0.05))
        .fill(if picked {
            t.text.alpha(0.09)
        } else {
            rune::Color::TRANSPARENT
        })
        .child(
            row()
                .w_full()
                .gap(10.0)
                .center_y()
                .child(icon)
                .child(
                    text(one_line(name))
                        .font(size::STRONG)
                        .color(t.text)
                        .truncate()
                        .grow(1.0)
                        .w(0.0),
                )
                .child(
                    text(meta)
                        .font(size::SMALL)
                        .color(t.muted)
                        .truncate()
                        .max_w(300.0),
                ),
        )
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The search marks each match as `[match]`. The text without the marks, and
/// where the matches are.
fn marked(snippet: &str) -> (String, Vec<(usize, usize)>) {
    let line = one_line(snippet);
    let (mut plain, mut marks) = (String::with_capacity(line.len()), Vec::new());
    let mut rest = line.as_str();
    while let Some((before, (found, after))) = rest
        .split_once('[')
        .and_then(|(b, r)| Some((b, r.split_once(']')?)))
    {
        plain += before;
        let start = plain.len();
        plain += found;
        marks.push((start, plain.len()));
        rest = after;
    }
    plain += rest;
    (plain, marks)
}

#[cfg(test)]
mod tests {
    use px_ui::{Api, Prefs};

    use super::*;

    #[test]
    fn matches_are_marked_without_the_brackets() {
        let (plain, marks) = marked("fix the [client]\n in é [login] page [");
        assert_eq!(plain, "fix the client in é login page [");
        let words: Vec<_> = marks.iter().map(|&(a, b)| &plain[a..b]).collect();
        assert_eq!(words, ["client", "login"]);
    }

    #[test]
    fn every_word_must_match_a_project() {
        let project = |name: &str, path: &str| Project {
            name: name.into(),
            root_path: Some(path.into()),
            ..Default::default()
        };
        let all = [project("Shop", "/work/shop"), project("Site", "/work/site")];
        let names = |q: &str| {
            matching(&all, q)
                .into_iter()
                .map(|p| p.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names("WORK sho"), ["Shop"]);
        assert_eq!(names("work").len(), 2);
        assert!(names(" ").is_empty());
    }

    #[test]
    fn the_keyboard_picks_and_opens_a_session() {
        let mut app = App::new(Api::waiting(), Prefs::default(), None);
        let tx = &mut Tx::default();
        open(&mut app, tx);
        let hit = |id: &str| Hit {
            session_id: id.into(),
            seq: Some(7),
            ..Default::default()
        };
        let palette = app.shell_mut::<Palette>();
        palette.sessions = vec![hit("a"), hit("b")];
        palette.state = State::Done;
        let press = |app: &mut App, key| {
            assert!(on_key(
                app,
                &KeyEvent {
                    key,
                    mods: Default::default()
                },
                &mut Tx::default()
            ))
        };
        press(&mut app, Key::Up);
        press(&mut app, Key::Enter);
        assert_eq!(app.route, Route::Session("b".into()));
        assert_eq!(app.slot::<SessionJump>().unwrap().0, Some(7));
        assert!(!app.slot::<Palette>().unwrap().open);
    }

    /// A palette with two projects, two fixes and one session.
    fn filled() -> App {
        let mut app = App::new(Api::waiting(), Prefs::default(), None);
        open(&mut app, &mut Tx::default());
        let palette = app.shell_mut::<Palette>();
        palette.field = TextEdit::new("login");
        palette.projects = [3, 4]
            .map(|id| Project {
                id,
                ..Default::default()
            })
            .into();
        palette.fixes = [Some("old".to_string()), None]
            .map(|session_id| Fix {
                session_id,
                ..Default::default()
            })
            .into();
        palette.sessions = vec![Hit {
            session_id: "s".into(),
            seq: Some(7),
            ..Default::default()
        }];
        palette.state = State::Done;
        app
    }

    fn press(app: &mut App, key: Key) {
        let event = KeyEvent {
            key,
            mods: Default::default(),
        };
        assert!(on_key(app, &event, &mut Tx::default()));
    }

    #[test]
    fn the_keyboard_goes_through_projects_fixes_and_sessions_and_around() {
        let mut app = filled();
        let picked = |app: &mut App| app.shell_mut::<Palette>().picked;
        for at in [1, 2, 3, 4, 0] {
            press(&mut app, Key::Down);
            assert_eq!(picked(&mut app), at);
        }
        press(&mut app, Key::Up);
        assert_eq!(picked(&mut app), 4);
        let work = Route::Work {
            project: None,
            tab: Default::default(),
        };
        let ends = [
            Route::project(3),
            Route::project(4),
            Route::Session("old".into()),
            work,
            Route::Session("s".into()),
        ];
        for (down, end) in ends.into_iter().enumerate() {
            let mut app = filled();
            for _ in 0..down {
                press(&mut app, Key::Down);
            }
            press(&mut app, Key::Enter);
            assert_eq!(app.route, end, "{down} down");
            assert!(!app.slot::<Palette>().unwrap().open);
        }
    }

    #[test]
    fn sessions_of_the_last_search_cannot_be_picked_during_the_next() {
        let mut app = filled();
        app.shell_mut::<Palette>().state = State::Searching;
        assert_eq!(app.shell_mut::<Palette>().targets().len(), 4);
        press(&mut app, Key::Up);
        assert_eq!(app.shell_mut::<Palette>().picked, 3);
    }
}
