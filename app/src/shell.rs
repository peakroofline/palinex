//! Everything around the pages, and which page shows.

use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use px_ui::data::Status;
use px_ui::glass::Level;
use px_ui::route::{CompareTab, Section};
use px_ui::{App, Route, Screen, Theme, api, glass, motion, widgets};
use rune::{Cx, El, Tx, WindowPlacement, el, memo};

use crate::{bench, notices, palette, scan, sidebar, topbar, updates};

/// Up to this width the sidebar is a drawer.
const NARROW: f32 = 760.0;
/// Between the glass and the edge of the window.
pub const EDGE: f32 = 8.0;
/// Room for the tabs of Compare.
const TABS: f32 = 42.0;
pub const LAYER: &str = "layer";

#[derive(Clone, Debug, Default, PartialEq, Hash)]
pub enum Engine {
    #[default]
    Starting,
    Ready,
    Failed(String),
}

/// The state of everything around the pages.
#[derive(Default)]
pub struct Shell {
    /// The window is closed, and Palinex waits in the tray.
    pub closed: bool,
    /// It closes at this time at the latest, on the clock of the window.
    pub leaving: Option<f64>,
    pub engine: Engine,
    /// The sidebar is open over the page, on a narrow window.
    pub drawer: bool,
    pub new_data: bool,
    pub status: Option<Status>,
    pub status_number: u64,
    /// The user started a scan.
    pub rescanning: bool,
    pub ask_sign_in: bool,
    pub sign_in_busy: bool,
    /// The user closes the window for the first time.
    pub closing: bool,
    /// When the engine started or the window opened again, on its clock.
    fresh_at: f64,
    pub place: Option<WindowPlacement>,
    pub update: updates::Update,
    /// The question before an update shows.
    pub ask_update: bool,
    seen: Option<Route>,
}

impl Shell {
    pub fn is_scanning(&self) -> bool {
        self.rescanning || self.is_indexing()
    }

    pub fn is_indexing(&self) -> bool {
        self.status.as_ref().is_some_and(|s| s.scanning())
    }
}

pub fn engine_changed(app: &mut App, tx: &mut Tx, engine: Engine) {
    let ready = engine == Engine::Ready;
    app.shell_mut::<Shell>().engine = engine;
    if ready {
        starts_fresh(app);
        scan::load_status(app, tx);
        notices::load(app);
    }
}

/// The pages load everything again, so earlier news is no news.
pub fn starts_fresh(app: &mut App) {
    let now = app.clock;
    app.shell_mut::<Shell>().fresh_at = now;
}

/// An agent wrote something. The open session gets its new messages. Anything
/// else waits for a click, so that the page does not change while the user
/// reads it. `sessions` is `None` when any session can have changed.
pub fn news(app: &mut App, _: &mut Tx, sessions: Option<Vec<String>>) {
    let open = match &app.route {
        Route::Session(id) => Some(id.clone()),
        _ => None,
    };
    if let Some(id) = open
        .as_ref()
        .filter(|id| sessions.as_ref().is_none_or(|s| s.contains(id)))
    {
        app.api
            .refresh(&format!("/api/sessions/{}", api::encode(id)));
    }
    if sessions.is_none_or(|s| s.iter().any(|id| Some(id) != open.as_ref())) {
        // News from before the page was read, such as the work of the engine at
        // its start.
        let now = app.clock;
        if now - app.shell_mut::<Shell>().fresh_at < 2.0 {
            scan::show_new_data(app);
        } else {
            app.shell_mut::<Shell>().new_data = true;
        }
    }
}

/// Another page starts with the newest data and without the drawer.
pub fn follow_route(app: &mut App) -> bool {
    let route = app.route.clone();
    let shell = app.shell_mut::<Shell>();
    if shell.seen.as_ref() == Some(&route) {
        return false;
    }
    shell.seen = Some(route);
    shell.drawer = false;
    if shell.new_data {
        scan::show_new_data(app);
    }
    px_settings::forget_keys(app);
    true
}

pub fn root(app: &App, cx: &mut Cx<App>) -> El {
    let t = Theme::of(app, cx);
    let default = Shell::default();
    let shell = app.slot::<Shell>().unwrap_or(&default);
    // See `window::leave`.
    if shell.closed {
        return el()
            .key("root")
            .w_full()
            .h_full()
            .fill(t.bg)
            .instant_changes();
    }
    let narrow = cx.window_width() <= NARROW;
    let left = if narrow {
        0.0
    } else {
        sidebar::width(app.prefs.sidebar_collapsed) + EDGE
    };

    // Times such as "5 min ago" are true for one minute.
    let minute = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() / 60);
    cx.wake_at_unix((minute as i64 + 1) * 60_000);
    let shows_times = matches!(
        app.route.section(),
        Section::Home | Section::Work | Section::Settings
    );

    let version = (
        app.revision(),
        &app.route,
        &shell.engine,
        app.api.is_connected(),
        shows_times.then_some(minute),
        t.dark,
        t.glass,
    );
    let content = el()
        .key("content")
        .pin(Some(left), Some(0.0), Some(0.0), Some(0.0))
        .motion(motion::GLIDE)
        .hold_landing_width()
        .child(memo("page", version, || page(app, shell, cx, &t)));
    bench::built(app);

    let mut all = el()
        .key("root")
        .w_full()
        .h_full()
        .fill(t.bg)
        .child(glass::backdrop(&t))
        .child(content)
        .child(topbar::view(app, shell, &t, left, narrow, minute))
        .children(sidebar::view(app, shell, &t, narrow))
        // The dialogs and menus of the pages.
        .child(
            el().key(LAYER)
                .absolute(0.0, 0.0)
                .w_full()
                .h_full()
                .overlay_target(LAYER),
        );
    all = all.children(palette::view(app, &t));
    all.children(notices::view(app, shell, &t))
}

fn page(app: &App, shell: &Shell, cx: &mut Cx<App>, t: &Rc<Theme>) -> El {
    let (key, screen): (String, Screen) = match &shell.engine {
        Engine::Failed(error) => ("stopped".into(), notices::stopped(t, error).into()),
        _ => (page_key(&app.route), route(app, cx)),
    };
    let tabs = match app.route {
        Route::Compare(tab) if key != "stopped" => Some(compare_tabs(t, tab)),
        _ => None,
    };
    let below = if tabs.is_some() { TABS } else { 0.0 };
    let mut page = el()
        .key(key)
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .transition(motion::page())
        .child(
            rune::col()
                .pin(Some(0.0), Some(below), Some(0.0), Some(0.0))
                .child(screen.body),
        )
        .children(tabs);
    for layer in screen.layer {
        page = page.portal(LAYER, layer);
    }
    el().w_full().h_full().child(page)
}

/// Doctor and the projects draw their own tabs. These float below the top bar,
/// and the page starts lower.
fn compare_tabs(t: &Theme, tab: CompareTab) -> El {
    const ALL: [CompareTab; 4] = [
        CompareTab::Run,
        CompareTab::Results,
        CompareTab::Sets,
        CompareTab::Replay,
    ];
    let names = ["Run a test", "Results", "Task sets", "Commit replay"];
    let choice = widgets::segmented(
        t,
        "compare tabs",
        &names,
        ALL.iter().position(|a| *a == tab).unwrap_or(0),
        |app, i, _| app.go(Route::Compare(ALL[i])),
    );
    glass::surface(t, Level::Bar, 11.0)
        .key("compare-tabs")
        .pin(Some(26.0), Some(60.0), None, None)
        .padding(2.0)
        .child(choice)
}

/// Tabs of one page change inside it. Only another page moves in.
fn page_key(route: &Route) -> String {
    match route {
        Route::Work {
            project: Some(id), ..
        } => format!("project {id}"),
        Route::Session(id) => format!("session {id}"),
        other => format!("{:?}", other.section()),
    }
}

fn route(app: &App, cx: &mut Cx<App>) -> Screen {
    if let Route::Session(_) = app.route {
        return px_session::view(app, cx);
    }
    match app.route.section() {
        Section::Home => px_home::view(app, cx),
        Section::Work => px_work::view(app, cx),
        Section::Compare => px_compare::view(app, cx),
        Section::Doctor => px_doctor::view(app, cx),
        Section::Trends => px_trends::view(app, cx),
        Section::Settings => px_settings::view(app, cx),
    }
}

#[cfg(test)]
mod tests {
    use px_ui::Prefs;
    use px_ui::route::WorkTab;

    use super::*;

    #[test]
    fn new_data_never_changes_the_page_under_the_user() {
        let mut app = App::new(px_ui::Api::waiting(), Prefs::default(), None);
        let tx = &mut Tx::default();
        app.go(Route::Session("a".into()));
        follow_route(&mut app);
        app.clock = 10.0;
        let before = app.revision();
        news(&mut app, tx, Some(vec!["b".into()]));
        assert_eq!(app.revision(), before);
        assert!(app.shell_mut::<Shell>().new_data);
        app.shell_mut::<Shell>().new_data = false;
        // Only the open session grows by itself.
        news(&mut app, tx, Some(vec!["a".into()]));
        assert!(app.revision() > before);
        assert!(!app.shell_mut::<Shell>().new_data);
        // The next page reads everything again.
        news(&mut app, tx, None);
        app.go(Route::Home);
        assert!(follow_route(&mut app));
        assert!(!app.shell_mut::<Shell>().new_data);
        assert!(!follow_route(&mut app));
    }

    #[test]
    fn a_tab_is_not_another_page() {
        let key = |project, tab| page_key(&Route::Work { project, tab });
        assert_eq!(
            key(Some(1), WorkTab::Overview),
            key(Some(1), WorkTab::Handoff)
        );
        assert_ne!(
            key(Some(1), WorkTab::Overview),
            key(Some(2), WorkTab::Overview)
        );
        assert_ne!(
            key(None, WorkTab::Overview),
            page_key(&Route::Session("1".into()))
        );
    }
}
