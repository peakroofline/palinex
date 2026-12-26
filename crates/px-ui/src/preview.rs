//! Draws one screen without a window, for pictures and tests:
//! `PALINEX_DB_PATH=seed.db cargo run -p px-home --example preview_home -- --snap out.png --size 1280x820 --scale 1`

use std::path::Path;
use std::sync::OnceLock;

use rune::{AppSpec, Cx, El, el};

use crate::widgets::Screen;
use crate::{Api, App, Prefs, Theme, glass};

pub type View = fn(&App, &mut Cx<App>) -> Screen;
static VIEW: OnceLock<View> = OnceLock::new();
static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();

/// An app over a copy of nothing: it reads the file at `database` itself, so
/// give it test data only.
pub fn app(database: &Path) -> App {
    let runtime = RUNTIME.get_or_init(|| tokio::runtime::Runtime::new().expect("a runtime starts"));
    let _inside = runtime.enter();
    let router = palinex_core::inproc::router_for(database).expect("the test database opens");
    App::new(
        Api::blocking(router, runtime.handle().clone()),
        Prefs::default(),
        None,
    )
}

#[allow(clippy::type_complexity)]
pub fn run(view: View, scenes: &'static [(&'static str, fn(&mut App))]) {
    VIEW.set(view).ok();
    let window = rune::App::new(AppSpec::<App> {
        scenes,
        poll: Some(|app, clock, tx| app.poll(clock, tx)),
        ..AppSpec::new("Preview", (1280.0, 820.0), init, root)
    });
    glass::install(window).run();
}

fn init() -> App {
    let path = std::env::var("PALINEX_DB_PATH").expect("PALINEX_DB_PATH names the test database");
    let mut app = app(Path::new(&path));
    if std::env::var("PX_THEME").as_deref() == Ok("light") {
        app.prefs.theme = crate::ThemeChoice::Light;
    }
    if std::env::var("PX_GLASS").as_deref() == Ok("off") {
        app.prefs.glass = false;
    }
    app
}

fn root(app: &App, cx: &mut Cx<App>) -> El {
    let t = Theme::of(app, cx);
    let screen = VIEW.get().expect("run sets the view")(app, cx);
    el().w_full()
        .h_full()
        .child(glass::backdrop(&t))
        .child(rune::col().w_full().h_full().child(screen.body))
        .children(screen.layer)
}
