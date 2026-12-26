//! New versions. An installed Palinex looks at the releases on GitHub,
//! downloads a newer one in the background, and asks before it installs it.
//! A copy that the installer did not make cannot replace itself, so it does
//! not look.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

use px_settings::{UpdateInfo, UpdateState};
use px_ui::App;
use rune::Tx;
use velopack::sources::{AutoSource, NoneSource};
use velopack::{UpdateCheck, UpdateManager, VelopackApp, VelopackAsset};

use crate::desktop::{self, Desktop};
use crate::shell::Shell;
use crate::tray;

const EVERY: Duration = Duration::from_secs(6 * 3600);
const RELEASES: &str = "https://github.com/peakroofline/palinex";

/// The user lets Palinex look by itself.
static BY_ITSELF: AtomicBool = AtomicBool::new(true);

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

static NOW: Mutex<Now> = Mutex::new(Now {
    shown: Update {
        busy: false,
        ready: None,
    },
    ask: None,
    ready: None,
});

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

/// The installer made this copy, so an update can replace it.
pub fn is_installed() -> bool {
    UpdateManager::new(NoneSource {}, None, None).is_ok()
}

/// Where new versions are. `PALINEX_UPDATE_URL` names a folder or an address
/// for a test. A measurement does not use the network.
fn feed(for_a_test: Option<String>, measures: bool) -> Option<String> {
    for_a_test
        .filter(|url| !url.trim().is_empty())
        .or_else(|| (!measures).then(|| RELEASES.into()))
}

pub fn start(desktop: &'static Desktop, by_itself: bool) {
    BY_ITSELF.store(by_itself, Ordering::Relaxed);
    let Some(feed) = feed(
        std::env::var("PALINEX_UPDATE_URL").ok(),
        std::env::var_os("PALINEX_BENCH").is_some(),
    ) else {
        return;
    };
    if !is_installed() {
        return;
    }
    let (ask, asked) = mpsc::channel();
    NOW.lock().unwrap().ask = Some(ask);
    // Settings shows its button only when this copy can update itself.
    desktop.mailbox.send(|app, _| {
        app.slot_mut::<UpdateInfo>();
    });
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
            if state().ready.is_some() || !by_user && !BY_ITSELF.load(Ordering::Relaxed) {
                continue;
            }
            show(desktop, UpdateState::Checking);
            let answer = look(desktop, &feed);
            show(
                desktop,
                match &answer {
                    Ok(Some(_)) => UpdateState::Ready,
                    Ok(None) => UpdateState::Current,
                    Err(error) => UpdateState::Failed(error.to_string()),
                },
            );
            match answer {
                Ok(Some(_)) => desktop.mailbox.send(|app, _| self::ask(app)),
                Ok(None) if by_user => desktop
                    .mailbox
                    .send(|app, tx| app.toast("Palinex is up to date.", false, tx)),
                Err(error) if by_user => {
                    desktop.mailbox.send(move |app, tx| {
                        app.toast(
                            format!("Palinex could not look for updates: {error}"),
                            true,
                            tx,
                        )
                    });
                }
                Err(error) => eprintln!("Palinex could not look for updates: {error}"),
                Ok(None) => {}
            }
        }
    };
    let _ = std::thread::Builder::new()
        .name("palinex-updates".into())
        .spawn(work);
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

/// Show the question. Nothing installs without its answer.
pub fn ask(app: &mut App) {
    app.shell_mut::<Shell>().ask_update = true;
}

/// Do what the user asked for in Settings.
pub fn act(app: &mut App) -> bool {
    BY_ITSELF.store(
        px_settings::updates_by_itself(&app.prefs),
        Ordering::Relaxed,
    );
    if !app
        .slot::<UpdateInfo>()
        .is_some_and(|i| i.check || i.install)
    {
        return false;
    }
    let info = app.slot_mut::<UpdateInfo>();
    let (asked, install) = (
        std::mem::take(&mut info.check),
        std::mem::take(&mut info.install),
    );
    if asked {
        check()
    }
    if install {
        ask(app)
    }
    true
}

/// Download a newer version. Its name, when there is one.
fn look(desktop: &'static Desktop, feed: &str) -> Result<Option<String>, velopack::Error> {
    let manager = UpdateManager::new(AutoSource::new(feed), None, None)?;
    let asset = match manager.check_for_updates()? {
        UpdateCheck::UpdateAvailable(update) => {
            let (progress, parts) = mpsc::channel::<i16>();
            let shows = std::thread::spawn(move || {
                for part in parts {
                    show(desktop, UpdateState::Loading(f32::from(part) / 100.0))
                }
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
    let sent = NOW
        .lock()
        .unwrap()
        .ask
        .as_ref()
        .is_some_and(|ask| ask.send(()).is_ok());
    if !sent && let Some(desktop) = desktop::get() {
        desktop.mailbox.send(|app, tx| app.toast("Only a copy from the installer can update itself. Get the new version from the releases on GitHub.", false, tx));
    }
}

/// The user said yes. Install the new version after this process ends, and
/// start it.
pub fn restart(tx: &mut Tx) {
    let now = NOW.lock().unwrap();
    let Some((manager, asset)) = &now.ready else {
        return;
    };
    match manager.wait_exit_then_apply_updates(asset, false, true, Vec::<String>::new()) {
        Ok(()) => tx.quit(),
        Err(error) => {
            let text = format!("The update did not start: {error}");
            if let Some(desktop) = desktop::get() {
                desktop
                    .mailbox
                    .send(move |app, tx| app.toast(text, true, tx));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn looks_at_github_unless_a_test_or_a_measurement_runs() {
        assert_eq!(feed(None, false).as_deref(), Some(RELEASES));
        assert_eq!(feed(Some(" ".into()), false).as_deref(), Some(RELEASES));
        assert_eq!(feed(Some("/feed".into()), true).as_deref(), Some("/feed"));
        assert_eq!(feed(None, true), None);
    }

    #[test]
    fn settings_only_open_the_question() {
        let mut app = App::new(px_ui::Api::waiting(), Default::default(), None);
        assert!(!act(&mut app));
        app.slot_mut::<UpdateInfo>().install = true;
        assert!(act(&mut app));
        assert!(app.shell_mut::<Shell>().ask_update);
        assert!(!app.slot::<UpdateInfo>().unwrap().install);
    }
}
