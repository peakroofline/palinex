//! The app around the window: it starts the engine, keeps it running, and
//! passes news between the engine, the window and the tray. Closing the window
//! frees its memory. The engine keeps running.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use palinex_core::config::AppConfig;
use palinex_core::database::{Database, default_db_path};
use palinex_core::engine::app::DesktopApp;
use palinex_core::engine::queue::Writer;
use palinex_core::engine::{Engine, Options, Started, lock};
use px_ui::api::Mailbox;
use px_ui::{Api, App, Prefs};
use rune::AppHandle;
use tokio::sync::{Notify, watch};

use crate::memory::Memory;
use crate::{bench, first, shell, sign_in, tray, updates, window};

#[derive(Clone, Copy)]
struct Start {
    hidden: bool,
    check_first: bool,
}

#[derive(Clone)]
pub enum State {
    Starting,
    Running(Writer),
    Failed(String),
}

pub struct Desktop {
    pub window: AppHandle<App>,
    pub mailbox: Mailbox,
    pub memory: Memory,
    start: Start,
    state: Mutex<State>,
    /// The user asked for a new start of the engine after an error.
    pub restart: Notify,
    /// Someone can see the window.
    pub visible: watch::Sender<bool>,
}

static DESKTOP: OnceLock<Desktop> = OnceLock::new();

/// `None` only in tests and pictures of the window.
pub fn get() -> Option<&'static Desktop> {
    #[cfg(test)]
    if let Some(desktop) = FOR_TEST.get() {
        return Some(desktop);
    }
    DESKTOP.get()
}

#[cfg(test)]
thread_local! {
    /// What `get` answers on the thread of one test.
    pub static FOR_TEST: std::cell::Cell<Option<&'static Desktop>> = const { std::cell::Cell::new(None) };
}

impl Desktop {
    /// Without a tray, and without a scan at the start.
    #[cfg(test)]
    pub fn for_test(window: AppHandle<App>, mailbox: Mailbox, memory: Memory) -> &'static Self {
        Box::leak(Box::new(Self {
            window,
            mailbox,
            memory,
            start: Start {
                hidden: false,
                check_first: false,
            },
            state: Mutex::new(State::Starting),
            restart: Notify::new(),
            visible: watch::Sender::new(true),
        }))
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    /// Close the files of an engine that stopped with its threads.
    #[cfg(test)]
    pub fn forget_engine(&self) {
        *self.state.lock().unwrap() = State::Starting;
    }

    pub fn writer(&self) -> Option<Writer> {
        match self.state() {
            State::Running(writer) => Some(writer),
            _ => None,
        }
    }

    fn set_state(&self, state: State) {
        let shown = match &state {
            State::Starting => shell::Engine::Starting,
            State::Running(_) => shell::Engine::Ready,
            State::Failed(error) => shell::Engine::Failed(error.clone()),
        };
        *self.state.lock().unwrap() = state;
        tray::refresh();
        self.mailbox
            .send(move |app, tx| shell::engine_changed(app, tx, shown));
    }
}

struct Controls(&'static Desktop);

impl DesktopApp for Controls {
    fn open_window(&self) {
        self.0.window.open();
    }

    fn starts_at_sign_in(&self) -> bool {
        sign_in::is_on()
    }

    fn set_start_at_sign_in(&self, on: bool) -> Result<()> {
        sign_in::set(on)?;
        self.0.memory.change(|m| m.asked_about_sign_in = true);
        tray::refresh();
        Ok(())
    }

    fn asks_about_sign_in(&self) -> bool {
        !self.0.memory.get().asked_about_sign_in && sign_in::can_be_on() && !sign_in::is_on()
    }
}

pub fn run(args: &[String]) -> Result<()> {
    let hidden = args.iter().any(|a| a == "--hidden");
    let database = default_db_path()?;
    // A second start opens the window of the first one.
    if let Some(port) = lock::holder(&database).map(|h| h.port).filter(|p| *p > 0)
        && first::open(port, hidden)
    {
        println!("Palinex is already open.");
        return Ok(());
    }
    #[cfg(windows)]
    if palinex_core::process::has_console() {
        first::start_detached(args)?;
        println!("Palinex runs in the tray.");
        return Ok(());
    }

    let folder = database.parent().context("the database has no folder")?;
    let memory = Memory::load(folder);
    let app = App::new(
        Api::waiting(),
        load_prefs(folder.join("rune-app.json")),
        Some(folder.join("rune-app.json")),
    );
    let updates_by_itself = px_settings::updates_by_itself(&app.prefs);
    let mailbox = app.api.mailbox.clone();
    let window = window::build(app, hidden, memory.get().window);
    let desktop = Desktop {
        window: window.handle(),
        mailbox,
        memory,
        start: Start {
            hidden,
            check_first: !args.iter().any(|a| a == "--no-scan"),
        },
        state: Mutex::new(State::Starting),
        restart: Notify::new(),
        visible: watch::Sender::new(!hidden),
    };
    let desktop = DESKTOP.get_or_init(|| desktop);
    std::thread::Builder::new()
        .name("palinex-engine".into())
        .spawn(move || keep_running(desktop))?;
    if hidden {
        // A window that is not there has no first frame to wait for.
        desktop.mailbox.send(|_, _| tray::create());
    }
    std::thread::spawn(sign_in::follow_a_moved_program);
    updates::start(desktop, updates_by_itself);
    window.run();
    Ok(())
}

pub fn load_prefs(file: PathBuf) -> Prefs {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_default()
}

/// Start the engine, and start it again when the user asks after an error.
pub fn keep_running(desktop: &'static Desktop) {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .thread_name("palinex")
        .enable_all()
        .build();
    let runtime = match runtime {
        Ok(runtime) => runtime,
        Err(e) => return desktop.set_state(State::Failed(e.to_string())),
    };
    runtime.block_on(keep_engine(desktop));
}

pub async fn keep_engine(desktop: &'static Desktop) {
    loop {
        let error = match tokio::spawn(run_engine(desktop)).await {
            Ok(Ok(())) => return,
            Ok(Err(e)) => format!("{e:#}"),
            Err(_) => "Palinex stopped after an error.".to_string(),
        };
        desktop.set_state(State::Failed(error));
        desktop.restart.notified().await;
        desktop.set_state(State::Starting);
    }
}

/// Returns without an error only when another Palinex runs already.
async fn run_engine(desktop: &'static Desktop) -> Result<()> {
    let database = default_db_path()?;
    // After an error, our own old engine needs a moment to let go.
    for _ in 0..25 {
        if lock::holder(&database).is_none_or(|h| h.process != std::process::id()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    let options = Options {
        db: Database::open(&database)?,
        config: AppConfig::load().unwrap_or_default(),
        check_first: desktop.start.check_first,
        app: Some(Arc::new(Controls(desktop))),
    };
    let engine = match Engine::start(options).await? {
        Started::Running(engine) => engine,
        Started::AlreadyOpen(port) => {
            if !first::open(port, desktop.start.hidden) {
                return Err(anyhow!(
                    "Another Palinex runs without a window, for example `palinex serve` of an earlier version. Stop it, then try again."
                ));
            }
            desktop.window.quit();
            return Ok(());
        }
    };
    let (router, runtime) = (engine.router.clone(), tokio::runtime::Handle::current());
    desktop.mailbox.send(move |app, _| {
        // Answers and errors of an engine that stopped say nothing now.
        app.api.forget_all();
        app.api.connect(router, runtime);
    });
    bench::engine_ready();
    let news = tokio::spawn(watch_changes(desktop, engine.writer.clone()));
    desktop.set_state(State::Running(engine.writer.clone()));
    let result = engine.wait().await;
    news.abort();
    result?;
    Err(anyhow!("The engine stopped."))
}

/// Tell the window when an agent wrote something. Nothing runs between two
/// changes, and nothing at all while nobody can see the window.
async fn watch_changes(desktop: &'static Desktop, writer: Writer) {
    let mut visible = desktop.visible.subscribe();
    let mut known = writer.changes.since(0).number;
    loop {
        if !*visible.borrow_and_update() && visible.wait_for(|v| *v).await.is_err() {
            return;
        }
        let since = tokio::select! {
            since = writer.changes.wait(known, Duration::from_secs(3600)) => since,
            _ = visible.changed() => continue,
        };
        known = since.number;
        if since.changed {
            desktop
                .mailbox
                .send(move |app, tx| shell::news(app, tx, since.sessions));
        }
    }
}
