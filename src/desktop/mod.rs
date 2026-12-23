//! The Windows app: a tray icon, the engine, and a window for the dashboard.
//! Closing the window frees its memory. The engine keeps running.

mod memory;
mod sign_in;
mod tray;
mod window;

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use tauri::{AppHandle, Manager, RunEvent};
use tokio::sync::Notify;

use crate::config::AppConfig;
use crate::database::{default_db_path, Database};
use crate::engine::app::DesktopApp;
use crate::engine::queue::Writer;
use crate::engine::{lock, Engine, Options, Started};
use memory::Memory;

enum State {
    Starting,
    Running { url: String, writer: Writer },
    Failed(String),
}

struct Desktop {
    state: Mutex<State>,
    /// Open the window when the engine is ready.
    window_wanted: AtomicBool,
    quitting: AtomicBool,
    restart: Notify,
    memory: Memory,
}

impl Desktop {
    fn url(&self) -> Option<String> {
        match &*self.state.lock().unwrap() {
            State::Running { url, .. } => Some(url.clone()),
            _ => None,
        }
    }

    fn writer(&self) -> Option<Writer> {
        match &*self.state.lock().unwrap() {
            State::Running { writer, .. } => Some(writer.clone()),
            _ => None,
        }
    }
}

struct Controls(AppHandle);

impl DesktopApp for Controls {
    fn open_window(&self) {
        window::open(&self.0);
    }

    fn starts_at_sign_in(&self) -> bool {
        sign_in::is_on()
    }

    fn set_start_at_sign_in(&self, on: bool) -> Result<()> {
        sign_in::set(on)?;
        let memory = &self.0.state::<Desktop>().memory;
        memory.change(|m| m.asked_about_sign_in = true);
        tray::refresh(&self.0);
        Ok(())
    }

    fn asks_about_sign_in(&self) -> bool {
        let memory = &self.0.state::<Desktop>().memory;
        !memory.get().asked_about_sign_in && !sign_in::is_on()
    }
}

/// Whether the arguments ask for the app, not for the browser version or a
/// terminal command.
pub fn is_wanted(args: &[String]) -> bool {
    crate::cli::subcommand_of(args).is_none()
        && !args.iter().any(|a| a == "--no-open" || a == "--demo")
}

pub fn run(args: &[String]) -> Result<()> {
    let hidden = args.iter().any(|a| a == "--hidden");
    let database = default_db_path()?;
    // A second start opens the window of the first one.
    if let Some(port) = lock::holder(&database).map(|h| h.port).filter(|p| *p > 0) {
        let url = format!("http://127.0.0.1:{port}");
        if tauri::async_runtime::block_on(open_first(&url, hidden)) {
            println!("Palinex is already open at {url}");
            return Ok(());
        }
    }
    if crate::process::has_console() {
        start_detached(args)?;
        println!("Palinex runs in the tray. Use `palinex serve` for the browser version.");
        return Ok(());
    }

    let folder = database.parent().context("the database has no folder")?;
    let desktop = Desktop {
        state: Mutex::new(State::Starting),
        window_wanted: AtomicBool::new(!hidden),
        quitting: AtomicBool::new(false),
        restart: Notify::new(),
        memory: Memory::load(folder),
    };
    let start = Start {
        hidden,
        port: crate::port_of(args),
        check_first: !args.iter().any(|a| a == "--no-scan"),
    };
    tauri::Builder::default()
        .manage(desktop)
        .on_window_event(window::on_event)
        .setup(move |app| {
            sign_in::follow_a_moved_program();
            tray::create(app.handle())?;
            tauri::async_runtime::spawn(keep_running(app.handle().clone(), start));
            Ok(())
        })
        .build(tauri::generate_context!())
        .context("the app could not start")?
        .run(|app, event| {
            // The engine continues when the window closes.
            if let RunEvent::ExitRequested {
                code: None, api, ..
            } = event
            {
                if !app.state::<Desktop>().quitting.load(Ordering::Relaxed) {
                    api.prevent_exit();
                }
            }
        });
    Ok(())
}

/// Ask the Palinex that runs already to show itself. `false` when it does not
/// answer. The browser version has no window, so its page opens.
async fn open_first(url: &str, hidden: bool) -> bool {
    let answer = async {
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()?;
        match hidden {
            true => client.get(format!("{url}/api/app")).send().await,
            false => client.post(format!("{url}/api/app/window")).send().await,
        }
    };
    let Ok(answer) = answer.await else {
        return false;
    };
    if !hidden && !answer.status().is_success() {
        let _ = webbrowser::open(url);
    }
    true
}

/// A terminal waits for its programs, so the app runs in a copy of itself.
fn start_detached(args: &[String]) -> Result<()> {
    const DETACHED_PROCESS: u32 = 0x8;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
    const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
    keep_output_to_ourselves();
    let start = |flags: u32| {
        Command::new(std::env::current_exe()?)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | flags)
            .spawn()
    };
    // Some terminals end their programs when they close. Not all of them let
    // a program leave.
    start(CREATE_BREAKAWAY_FROM_JOB).or_else(|_| start(0))?;
    Ok(())
}

/// A program that reads our output waits until every process that has it ends.
/// So the copy must not get it.
fn keep_output_to_ourselves() {
    use std::os::windows::io::{AsRawHandle, RawHandle};
    #[link(name = "kernel32")]
    extern "system" {
        fn SetHandleInformation(handle: RawHandle, mask: u32, flags: u32) -> i32;
    }
    const HANDLE_FLAG_INHERIT: u32 = 1;
    for handle in [
        std::io::stdin().as_raw_handle(),
        std::io::stdout().as_raw_handle(),
        std::io::stderr().as_raw_handle(),
    ] {
        // SAFETY: these handles stay open while the process runs. The call
        // fails without an effect for one that does not exist.
        unsafe { SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) };
    }
}

#[derive(Clone, Copy)]
struct Start {
    hidden: bool,
    port: Option<u16>,
    check_first: bool,
}

fn set_state(app: &AppHandle, state: State) {
    *app.state::<Desktop>().state.lock().unwrap() = state;
    tray::refresh(app);
}

/// Start the engine, and start it again when the user asks after an error.
async fn keep_running(app: AppHandle, start: Start) {
    loop {
        let engine = tauri::async_runtime::spawn(run_engine(app.clone(), start));
        let error = match engine.await {
            Ok(Ok(())) => return,
            Ok(Err(e)) => format!("{e:#}"),
            Err(_) => "Palinex stopped after an error.".to_string(),
        };
        let desktop = app.state::<Desktop>();
        set_state(&app, State::Failed(error.clone()));
        if desktop.window_wanted.swap(false, Ordering::Relaxed) {
            show_message(&format!("Palinex could not start.\n\n{error}"), true);
        }
        desktop.restart.notified().await;
        set_state(&app, State::Starting);
    }
}

/// Returns without an error only when another Palinex runs already.
async fn run_engine(app: AppHandle, start: Start) -> Result<()> {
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
        port: start.port,
        demo: false,
        check_first: start.check_first,
        app: Some(Arc::new(Controls(app.clone()))),
    };
    let engine = match Engine::start(options).await? {
        Started::Running(engine) => engine,
        Started::AlreadyOpen(url) => {
            open_first(&url, start.hidden).await;
            app.exit(0);
            return Ok(());
        }
    };
    let (url, writer) = (engine.url.clone(), engine.writer.clone());
    set_state(&app, State::Running { url, writer });
    let desktop = app.state::<Desktop>();
    if desktop.window_wanted.swap(false, Ordering::Relaxed) {
        window::open(&app);
    }
    engine.wait().await?;
    Err(anyhow!("The dashboard stopped."))
}

fn quit(app: &AppHandle) {
    let desktop = app.state::<Desktop>();
    desktop.quitting.store(true, Ordering::Relaxed);
    // The window saves the settings of the page when it closes.
    if !window::close(app) {
        app.exit(0);
    }
}

/// Shows a message without waiting for the answer.
fn show_message(text: &str, is_error: bool) {
    #[link(name = "user32")]
    extern "system" {
        fn MessageBoxW(window: isize, text: *const u16, title: *const u16, kind: u32) -> i32;
    }
    const ERROR: u32 = 0x10;
    const INFORMATION: u32 = 0x40;
    const FOREGROUND: u32 = 0x1_0000;
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
    let (text, title) = (wide(text), wide("Palinex"));
    let kind = FOREGROUND | if is_error { ERROR } else { INFORMATION };
    std::thread::spawn(move || {
        // SAFETY: both texts end with a zero and live until the call returns.
        unsafe { MessageBoxW(0, text.as_ptr(), title.as_ptr(), kind) }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_start_opens_the_app() {
        let wanted = |args: &str| {
            let args: Vec<String> = args.split_whitespace().map(str::to_string).collect();
            is_wanted(&args)
        };
        assert!(wanted(""));
        assert!(wanted("--hidden"));
        assert!(wanted("--port 8500 --no-scan"));
        for other in [
            "serve",
            "--port 8500 serve",
            "--no-open",
            "--demo",
            "mcp",
            "scan --background",
            "recall words",
        ] {
            assert!(!wanted(other), "{other}");
        }
    }
}
