//! The real window, without a screen: a test clicks what a user clicks and
//! reads what a user reads. All data is synthetic. Nothing here uses the
//! network, the files of the user or the start at sign-in.

mod compare;
mod pages;
mod start;
mod updates;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Bytes;
use axum::http::{Method, StatusCode, Uri};
use palinex_core::engine::app::{self as desktop_routes, DesktopApp};
use px_ui::api::Mailbox;
use px_ui::{Api, App, Route};
use rune::{Env, Runtime};
use serde_json::{Value, json};

use crate::desktop::{self, Desktop};
use crate::memory::Memory;
use crate::{shell, window};

/// The update that waits is one value for the whole process, so one window
/// runs at a time.
pub fn one_at_a_time() -> MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(|broken| broken.into_inner())
}

fn runtime() -> &'static tokio::runtime::Runtime {
    static RUNTIME: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| tokio::runtime::Runtime::new().unwrap())
}

/// The folder of this process. It has everything that the tests write.
fn home() -> PathBuf {
    std::env::temp_dir().join(format!("palinex_window_tests_{}", std::process::id()))
}

/// Hide the real user from the engine, as `app/tests/end_to_end.rs` does.
fn hide_the_user() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let home = home();
        let set = [
            ("HOME", home.clone()),
            ("USERPROFILE", home.clone()),
            ("APPDATA", home.join("AppData/Roaming")),
            ("LOCALAPPDATA", home.join("AppData/Local")),
            ("PALINEX_DB_PATH", home.join("engine/palinex.db")),
            ("PALINEX_CONFIG_PATH", home.join("engine/config.toml")),
            ("PALINEX_WSL_ROOT", home.join("wsl")),
            ("PALINEX_PRICE_UPDATE", "off".into()),
        ];
        let remove = [
            "XDG_DATA_HOME",
            "XDG_CONFIG_HOME",
            "GEMINI_CLI_HOME",
            "ANTIGRAVITY_BRAIN_DIR",
            "PI_CODING_AGENT_DIR",
            "DSH_HOME",
            "DSH_SESSIONS_DIR",
            "HERMES_HOME",
            "VIBE_HOME",
            "FIREWORKS_API_KEY",
            "OPENROUTER_API_KEY",
        ];
        // SAFETY: this runs once, before the first window of the tests. The
        // other tests of this program use the environment only through `std`,
        // which has a lock for it.
        unsafe {
            set.iter()
                .for_each(|(name, value)| std::env::set_var(name, value));
            remove.iter().for_each(|name| std::env::remove_var(name));
        }
    });
}

#[derive(Clone, Copy, PartialEq)]
pub enum Data {
    /// The synthetic projects, sessions and task sets of `test_workspace`.
    Full,
    Empty,
}

/// The folder of one window. One window runs at a time, so everything that the
/// tests wrote goes with the last owner of the folder.
#[derive(Clone)]
pub struct Folder(Arc<Files>);

struct Files(PathBuf);

impl std::ops::Deref for Folder {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0.0
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        // Windows keeps a file until the last thread that uses it closes it.
        let start = Instant::now();
        while let Err(error) = std::fs::remove_dir_all(home()) {
            if !home().exists() {
                return;
            }
            if start.elapsed() > Duration::from_secs(10) {
                assert!(std::thread::panicking(), "the files stay: {error}");
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// A new folder with its own database.
fn new_folder(data: Data) -> Folder {
    static NUMBER: AtomicUsize = AtomicUsize::new(0);
    static FULL: OnceLock<Vec<u8>> = OnceLock::new();
    hide_the_user();
    let number = NUMBER.fetch_add(1, Ordering::Relaxed);
    let folder = Folder(Arc::new(Files(home().join(number.to_string()))));
    std::fs::create_dir_all(&*folder).unwrap();
    if data == Data::Full {
        let full = FULL.get_or_init(|| {
            let file = home().join("full.db");
            palinex_core::test_workspace::seed(&file).unwrap();
            std::fs::read(file).unwrap()
        });
        std::fs::write(folder.join("palinex.db"), full).unwrap();
    }
    folder
}

/// Stands for the start at sign-in of the system.
#[derive(Default)]
pub struct SignIn {
    pub on: AtomicBool,
    pub asks: AtomicBool,
    pub fails: AtomicBool,
}

impl DesktopApp for SignIn {
    fn open_window(&self) {}

    fn starts_at_sign_in(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    fn set_start_at_sign_in(&self, on: bool) -> anyhow::Result<()> {
        anyhow::ensure!(!self.fails.load(Ordering::Relaxed), "Access is denied.");
        self.on.store(on, Ordering::Relaxed);
        self.asks.store(false, Ordering::Relaxed);
        Ok(())
    }

    fn asks_about_sign_in(&self) -> bool {
        self.asks.load(Ordering::Relaxed)
    }
}

/// `POST /api/benchmarks/import` and its body.
type Call = (String, Value);

/// Sits between the window and the real routes. A test can give an answer for
/// a route, and reads which changes the window asked for.
#[derive(Clone, Default)]
pub struct Calls {
    answers: Arc<Mutex<Vec<(String, u16, Value)>>>,
    changes: Arc<Mutex<Vec<Call>>>,
}

impl Calls {
    /// Answer every call that starts with `call`, such as `GET /api/projects`.
    pub fn answer(&self, call: &str, status: u16, body: Value) {
        self.answers
            .lock()
            .unwrap()
            .insert(0, (call.into(), status, body));
    }

    pub fn fail(&self, call: &str, error: &str) {
        self.answer(call, 500, json!({ "error": error }));
    }

    /// The real routes answer again.
    pub fn work_again(&self) {
        self.answers.lock().unwrap().clear();
    }

    /// The bodies of the changes that start with `call`.
    pub fn sent(&self, call: &str) -> Vec<Value> {
        let changes = self.changes.lock().unwrap();
        let sent = changes.iter().filter(|(name, _)| name.starts_with(call));
        sent.map(|(_, body)| body.clone()).collect()
    }

    fn known_answer(&self, call: &str, body: &Value) -> Option<(u16, Value)> {
        let answers = self.answers.lock().unwrap();
        let known = answers.iter().find(|(start, ..)| call.starts_with(start));
        if let Some((_, status, body)) = known {
            return Some((*status, body.clone()));
        }
        // These start agents or Docker on the computer of the user.
        if call.starts_with("GET /api/arena/harnesses") {
            return Some((200, json!([])));
        }
        if call.starts_with("GET /api/environments/backends") {
            return Some((200, json!({})));
        }
        // A change can scan, run code or use the network, so a test names it.
        let runs_code = body["run_execution_check"] == true;
        let safe = call.starts_with("GET ")
            || call.starts_with("POST /api/benchmarks/import")
            || call.starts_with("POST /api/app")
            || call.starts_with("POST /api/benchmarks/")
                && call.ends_with("/validate")
                && !runs_code;
        (!safe).then(|| (403, json!({ "error": format!("No test may call {call}.") })))
    }

    fn router(&self, database: &Path, sign_in: Arc<SignIn>) -> Router {
        let _inside = runtime().enter();
        let pages = palinex_core::inproc::router_for(database).unwrap();
        let desktop = desktop_routes::routes(Some(sign_in));
        let calls = self.clone();
        Router::new().fallback(move |method: Method, uri: Uri, body: Bytes| async move {
            let call = format!("{method} {uri}");
            let change: Value = serde_json::from_slice(&body).unwrap_or_default();
            if method != Method::GET {
                let mut changes = calls.changes.lock().unwrap();
                changes.push((call.clone(), change.clone()));
            }
            if let Some((status, body)) = calls.known_answer(&call, &change) {
                let status = StatusCode::from_u16(status).unwrap();
                return (status, Bytes::from(body.to_string()));
            }
            let to = if uri.path() == "/api/app" {
                desktop
            } else {
                pages
            };
            let body = (method != Method::GET).then(|| body.to_vec());
            let (status, body) =
                palinex_core::inproc::call(to, method, &uri.to_string(), body).await;
            (StatusCode::from_u16(status).unwrap(), body)
        })
    }
}

/// One start of Palinex with its window.
pub struct Palinex {
    pub rt: Runtime<App>,
    pub calls: Calls,
    pub sign_in: Arc<SignIn>,
    pub desktop: &'static Desktop,
    /// The threads of the real engine, in a test that starts it.
    pub engine: Option<tokio::runtime::Runtime>,
    pub folder: Folder,
    one: Option<MutexGuard<'static, ()>>,
}

impl Palinex {
    /// The engine runs and Home is open.
    pub fn open(data: Data) -> Self {
        Self::open_with(data, |_, _| {})
    }

    /// `before` changes the answers and the start at sign-in before the engine
    /// is ready.
    pub fn open_with(data: Data, before: impl FnOnce(&Calls, &SignIn)) -> Self {
        let one = one_at_a_time();
        Self::start(new_folder(data), one, before)
    }

    /// Quit, and start again with the same files.
    pub fn restart(mut self) -> Self {
        let (folder, one) = (self.folder.clone(), self.one.take().unwrap());
        drop(self);
        Self::start(folder, one, |_, _| {})
    }

    fn start(
        folder: Folder,
        one: MutexGuard<'static, ()>,
        before: impl FnOnce(&Calls, &SignIn),
    ) -> Self {
        let (calls, sign_in) = (Calls::default(), Arc::new(SignIn::default()));
        before(&calls, &sign_in);
        let router = calls.router(&folder.join("palinex.db"), sign_in.clone());
        let api = Api::blocking(router, runtime().handle().clone());
        let mut palinex = Self::with(api, folder, one, calls, sign_in);
        palinex
            .mailbox()
            .send(|app, tx| shell::engine_changed(app, tx, shell::Engine::Ready));
        palinex.settle();
        palinex
    }

    /// The window before the engine answers.
    fn waiting() -> Self {
        let one = one_at_a_time();
        let folder = new_folder(Data::Empty);
        Self::with(
            Api::waiting(),
            folder,
            one,
            Calls::default(),
            Arc::default(),
        )
    }

    fn with(
        api: Api,
        folder: Folder,
        one: MutexGuard<'static, ()>,
        calls: Calls,
        sign_in: Arc<SignIn>,
    ) -> Self {
        crate::updates::start_again(None);
        let prefs = folder.join("rune-app.json");
        let app = App::new(api, desktop::load_prefs(prefs.clone()), Some(prefs));
        let mailbox = app.api.mailbox.clone();
        let window = window::build(app, false, None);
        let desktop = Desktop::for_test(window.handle(), mailbox, Memory::load(&folder));
        desktop::FOR_TEST.set(Some(desktop));
        // So high that no page has to scroll.
        let rt = window.headless_runtime((1400.0, 9000.0), Env::new(true, 1.0));
        Self {
            rt,
            calls,
            sign_in,
            desktop,
            engine: None,
            folder,
            one: Some(one),
        }
    }

    pub fn mailbox(&self) -> Mailbox {
        self.desktop.mailbox.clone()
    }

    pub fn go(&mut self, route: Route) {
        self.mailbox().send(move |app, _| app.go(route));
        self.settle();
    }

    /// Show what arrived, and end all movement.
    pub fn settle(&mut self) {
        for _ in 0..4 {
            self.rt.frame(1.0 / 60.0);
        }
        self.rt.settle_all();
        self.rt.frame(1.0 / 60.0);
    }

    /// Wait for work on other threads.
    #[track_caller]
    pub fn wait_for(&mut self, what: &str, is: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        loop {
            self.settle();
            if is(self) {
                return;
            }
            assert!(
                start.elapsed() < Duration::from_secs(20),
                "waited for {what}, and saw:\n{}",
                self.words()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Whether the window asked to end Palinex since the last question.
    pub fn quits(&mut self) -> bool {
        self.rt.take_shell_request().is_some()
    }

    /// Everything that a user can read now.
    pub fn words(&self) -> String {
        let elements = self.rt.elements();
        let live = elements.iter().filter(|e| !e.exiting);
        let words: Vec<&str> = live
            .filter_map(|e| e.text.as_deref())
            .filter(|text| !text.trim().is_empty())
            .collect();
        words.join("\n")
    }

    pub fn sees(&self, words: &str) -> bool {
        self.words().contains(words)
    }

    #[track_caller]
    pub fn must_see(&self, words: &str) {
        assert!(self.sees(words), "no {words:?} in:\n{}", self.words());
    }

    #[track_caller]
    pub fn must_not_see(&self, words: &str) {
        assert!(!self.sees(words), "{words:?} is in:\n{}", self.words());
    }

    pub fn has(&self, role: &str, name: &str) -> bool {
        !self.rt.find_all_by_role(role, name).is_empty()
    }

    pub fn prefs_file(&self) -> PathBuf {
        self.folder.join("rune-app.json")
    }

    /// The state of a switch.
    #[track_caller]
    pub fn is_on(&self, switch: &str) -> bool {
        fn find<'a>(node: &'a Value, name: &str) -> Option<&'a Value> {
            if node["role"] == "switch" && node["name"] == name {
                return Some(node);
            }
            match node {
                Value::Object(all) => all.values().find_map(|child| find(child, name)),
                Value::Array(all) => all.iter().find_map(|child| find(child, name)),
                _ => None,
            }
        }
        let tree = self.rt.accessibility_json().to_string();
        let tree = serde_json::from_str(&tree).unwrap();
        let found = find(&tree, switch).unwrap_or_else(|| panic!("no switch {switch:?}"));
        let states = found["states"].as_array().unwrap();
        assert!(states.contains(&json!("checked")) != states.contains(&json!("unchecked")));
        states.contains(&json!("checked"))
    }

    #[track_caller]
    pub fn click(&mut self, role: &str, name: &str) {
        if let Err(error) = self.rt.try_click_by_role(role, name) {
            panic!("{error}\n{}", self.words());
        }
        self.settle();
    }

    /// Replace the text of a field, as a user does with Ctrl+A and Ctrl+V.
    #[track_caller]
    pub fn write(&mut self, field: &str, text: &str) {
        self.click("textbox", field);
        self.rt.key(rune::KeyEvent {
            key: rune::Key::Command('a'),
            mods: rune::Mods {
                cmd: true,
                ..Default::default()
            },
        });
        self.rt.paste(text);
        self.settle();
    }
}

impl Drop for Palinex {
    fn drop(&mut self) {
        desktop::FOR_TEST.set(None);
        crate::updates::start_again(None);
        if let Some(engine) = self.engine.take() {
            engine.shutdown_timeout(Duration::from_secs(5));
            self.desktop.forget_engine();
        }
    }
}
