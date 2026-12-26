//! New versions. Palinex downloads one in the background and installs it only
//! after a click. Without `PALINEX_UPDATE_URL` it asks nobody.

use std::sync::Mutex;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

use px_settings::{UpdateInfo, UpdateState};
use px_ui::App;
use rune::Tx;
use velopack::sources::AutoSource;
use velopack::{UpdateCheck, UpdateManager, VelopackApp, VelopackAsset};

use crate::desktop::{self, Desktop};
use crate::shell::Shell;
use crate::tray;

const EVERY: Duration = Duration::from_secs(6 * 3600);

/// What the window and the tray show.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Update {
    pub busy: bool,
    /// The version that is on the disk and waits for a restart.
    pub ready: Option<String>,
}

struct Now {
    shown: Update,
    ask: Option<Sender<()>>,
    ready: Option<(UpdateManager, VelopackAsset)>,
}

static NOW: Mutex<Now> = Mutex::new(Now { shown: Update { busy: false, ready: None }, ask: None, ready: None });

/// The installer starts the program with its own arguments. This ends the
/// process then. It never installs an update by itself.
pub fn run_hooks() {
    let app = VelopackApp::build().set_auto_apply_on_startup(false);
    #[cfg(windows)]
    let app = app.on_before_uninstall_fast_callback(|_| drop(crate::sign_in::set(false)));
    let mut app = app;
    app.run();
}

pub fn state() -> Update {
    NOW.lock().unwrap().shown.clone()
}

fn feed() -> Option<String> {
    std::env::var("PALINEX_UPDATE_URL").ok().filter(|url| !url.trim().is_empty())
}

pub fn start(desktop: &'static Desktop) {
    let Some(feed) = feed() else { return };
    let (ask, asked) = mpsc::channel();
    NOW.lock().unwrap().ask = Some(ask);
    // Settings shows its button only when this copy can update itself.
    desktop.mailbox.send(|app, _| { app.slot_mut::<UpdateInfo>(); });
    let work = move || {
        // The first picture comes before the first question.
        let mut wait = Duration::from_secs(3);
        loop {
            let by_user = match asked.recv_timeout(wait) {
                Ok(()) => true,
                Err(RecvTimeoutError::Timeout) => false,
                Err(RecvTimeoutError::Disconnected) => return,
            };
            wait = EVERY;
            if state().ready.is_some() {
                continue;
            }
            show(desktop, UpdateState::Checking);
            let answer = look(desktop, &feed);
            show(desktop, match &answer {
                Ok(Some(_)) => UpdateState::Ready,
                Ok(None) => UpdateState::Current,
                Err(error) => UpdateState::Failed(error.to_string()),
            });
            if by_user {
                let (text, bad) = match answer {
                    Ok(Some(version)) => (format!("Palinex {version} is ready. Restart to update."), false),
                    Ok(None) => ("Palinex is up to date.".into(), false),
                    Err(error) => (format!("Palinex could not look for updates: {error}"), true),
                };
                desktop.mailbox.send(move |app, tx| app.toast(text, bad, tx));
            } else if let Err(error) = answer {
                eprintln!("Palinex could not look for updates: {error}");
            }
        }
    };
    let _ = std::thread::Builder::new().name("palinex-updates".into()).spawn(work);
}

fn show(desktop: &Desktop, state: UpdateState) {
    let shown = {
        let mut now = NOW.lock().unwrap();
        now.shown.busy = matches!(state, UpdateState::Checking | UpdateState::Loading(_));
        now.shown.clone()
    };
    if !matches!(state, UpdateState::Loading(_)) {
        tray::refresh();
    }
    desktop.mailbox.send(move |app, _| {
        app.shell_mut::<Shell>().update = shown;
        app.slot_mut::<UpdateInfo>().state = state;
    });
}

/// Do what the user asked for in Settings.
pub fn act(app: &mut App, tx: &mut Tx) -> bool {
    if !app.slot::<UpdateInfo>().is_some_and(|i| i.check || i.install) {
        return false;
    }
    let info = app.slot_mut::<UpdateInfo>();
    let (asked, install) = (std::mem::take(&mut info.check), std::mem::take(&mut info.install));
    if asked { check() }
    if install { restart(tx) }
    true
}

/// Download a newer version. Its name, when there is one.
fn look(desktop: &'static Desktop, feed: &str) -> Result<Option<String>, velopack::Error> {
    let manager = UpdateManager::new(AutoSource::new(feed), None, None)?;
    let asset = match manager.check_for_updates()? {
        UpdateCheck::UpdateAvailable(update) => {
            let (progress, parts) = mpsc::channel::<i16>();
            let shows = std::thread::spawn(move || {
                for part in parts { show(desktop, UpdateState::Loading(f32::from(part) / 100.0)) }
            });
            let loaded = manager.download_updates(&update, Some(progress));
            // So that no late part covers the end.
            let _ = shows.join();
            loaded?;
            update.TargetFullRelease.clone()
        }
        // An earlier start downloaded it and nobody restarted.
        _ => match manager.get_update_pending_restart() {
            Some(asset) => asset,
            None => return Ok(None),
        },
    };
    let version = asset.Version.clone();
    let mut now = NOW.lock().unwrap();
    now.shown.ready = Some(version.clone());
    now.ready = Some((manager, asset));
    Ok(Some(version))
}

/// The user asks now.
pub fn check() {
    let sent = NOW.lock().unwrap().ask.as_ref().is_some_and(|ask| ask.send(()).is_ok());
    if !sent && let Some(desktop) = desktop::get() {
        desktop.mailbox.send(|app, tx| app.toast("This copy of Palinex has no address for updates.", false, tx));
    }
}

/// Install the new version after this process ends, and start it.
pub fn restart(tx: &mut Tx) {
    let now = NOW.lock().unwrap();
    let Some((manager, asset)) = &now.ready else { return };
    match manager.wait_exit_then_apply_updates(asset, false, true, Vec::<String>::new()) {
        Ok(()) => tx.quit(),
        Err(error) => {
            let text = format!("The update did not start: {error}");
            if let Some(desktop) = desktop::get() {
                desktop.mailbox.send(move |app, tx| app.toast(text, true, tx));
            }
        }
    }
}
