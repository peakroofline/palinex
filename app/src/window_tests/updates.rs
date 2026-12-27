//! A new version: Palinex downloads it, asks, and installs it only after a
//! click on "Update now".

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use px_settings::UpdateInfo;
use px_ui::Route;
use rune::tray::{TrayEvent, TrayItem};

use super::{Data, Palinex};
use crate::desktop::State;
use crate::{tray, updates};

const QUESTION: &str = "Update to Palinex 9.9.9?";
const AT_ONCE: Duration = Duration::from_millis(1);
const NEVER: Duration = Duration::from_secs(3600);

/// What the installed copy did.
#[derive(Clone, Default)]
struct Done {
    looks: Arc<AtomicUsize>,
    installs: Arc<AtomicUsize>,
}

impl Done {
    fn looks(&self) -> usize {
        self.looks.load(Ordering::SeqCst)
    }

    fn installs(&self) -> usize {
        self.installs.load(Ordering::SeqCst)
    }
}

/// What the releases answer.
#[derive(Clone, Copy)]
enum Releases {
    Newer,
    Same,
    NoNetwork,
    /// The download works, but the installer does not start.
    BrokenInstaller,
}

/// Make this window a copy from the installer. It looks for a new version
/// after `first`, and when the user asks.
fn installed(palinex: &mut Palinex, first: Duration, releases: Releases) -> Done {
    let (ask, asked) = mpsc::channel();
    updates::start_again(Some(ask));
    let mailbox = palinex.mailbox();
    mailbox.send(|app, _| {
        app.slot_mut::<UpdateInfo>();
    });
    palinex.settle();
    let done = Done::default();
    let counts = done.clone();
    let look = move || {
        counts.looks.fetch_add(1, Ordering::SeqCst);
        let installs = counts.installs.clone();
        let error = |text: &str| velopack::Error::Other(text.into());
        match releases {
            Releases::Same => return Ok(None),
            Releases::NoNetwork => return Err(error("no network")),
            Releases::Newer | Releases::BrokenInstaller => {}
        }
        updates::downloaded(
            "9.9.9",
            Box::new(move || {
                installs.fetch_add(1, Ordering::SeqCst);
                match releases {
                    Releases::BrokenInstaller => Err(error("no installer")),
                    _ => Ok(()),
                }
            }),
        );
        Ok(Some("9.9.9".into()))
    };
    std::thread::spawn(move || updates::keep_looking(&asked, first, &mailbox, look));
    done
}

/// A window that just asked its question.
fn asks() -> (Palinex, Done) {
    let mut palinex = Palinex::open(Data::Full);
    let done = installed(&mut palinex, AT_ONCE, Releases::Newer);
    palinex.wait_for("the question", |p| p.sees(QUESTION));
    (palinex, done)
}

/// The label and the ID of the entry for updates in the menu of the tray.
fn tray_entry(palinex: &Palinex) -> (String, String) {
    let menu = tray::menu(&palinex.desktop.state(), false, false, updates::state());
    menu.into_iter()
        .find_map(|item| match item {
            TrayItem::Action {
                id,
                label,
                enabled: true,
            } if label.to_lowercase().contains("update") => Some((label, id)),
            _ => None,
        })
        .expect("the tray has an entry for updates")
}

fn click_in_tray(palinex: &mut Palinex, id: String) {
    tray::on_event(palinex.desktop, TrayEvent::Menu(id));
    palinex.settle();
}

#[track_caller]
fn installed_nothing(palinex: &mut Palinex, done: &Done) {
    assert_eq!(done.installs(), 0, "an update installed without a yes");
    assert!(!palinex.quits(), "Palinex closed without a yes");
}

#[test]
fn a_download_only_asks() {
    let (mut palinex, done) = asks();
    palinex.must_see("Palinex closes, installs the update and opens again.");
    // Time and other pages do not answer the question.
    palinex.go(Route::Trends);
    palinex.rt.frame_after_gap(3600.0);
    palinex.settle();
    palinex.must_see(QUESTION);
    installed_nothing(&mut palinex, &done);
}

#[test]
fn later_closes_the_question_and_installs_nothing() {
    let (mut palinex, done) = asks();
    palinex.click("button", "Later");
    palinex.must_not_see(QUESTION);
    installed_nothing(&mut palinex, &done);
    // It does not come back by itself.
    palinex.go(Route::Trends);
    palinex.must_not_see(QUESTION);
    installed_nothing(&mut palinex, &done);
}

#[test]
fn update_now_installs_once_and_quits() {
    let (mut palinex, done) = asks();
    installed_nothing(&mut palinex, &done);
    palinex.click("button", "Update now");
    assert_eq!(done.installs(), 1);
    assert!(palinex.quits());
}

#[test]
fn an_installer_that_does_not_start_leaves_palinex_open() {
    let mut palinex = Palinex::open(Data::Full);
    let done = installed(&mut palinex, AT_ONCE, Releases::BrokenInstaller);
    palinex.wait_for("the question", |p| p.sees(QUESTION));
    palinex.click("button", "Update now");
    assert_eq!(done.installs(), 1);
    palinex.must_see("The update did not start: no installer");
    assert!(!palinex.quits());
}

#[test]
fn the_top_bar_leads_to_the_question() {
    let mut palinex = Palinex::open(Data::Full);
    assert!(!palinex.has("button", "Update…"));
    let done = installed(&mut palinex, AT_ONCE, Releases::Newer);
    palinex.wait_for("the question", |p| p.sees(QUESTION));
    palinex.click("button", "Later");
    palinex.click("button", "Update…");
    palinex.must_see(QUESTION);
    installed_nothing(&mut palinex, &done);
}

#[test]
fn the_tray_leads_to_the_question() {
    let (mut palinex, done) = asks();
    palinex.click("button", "Later");
    let (label, id) = tray_entry(&palinex);
    assert_eq!(label, "Update to 9.9.9…");
    click_in_tray(&mut palinex, id);
    palinex.must_see(QUESTION);
    installed_nothing(&mut palinex, &done);
}

#[test]
fn settings_lead_to_the_question() {
    let (mut palinex, done) = asks();
    palinex.click("button", "Later");
    palinex.go(Route::Settings);
    palinex.must_see("A new version is ready to install.");
    palinex
        .rt
        .click_by_role_in("updates card", "button", "Update…");
    palinex.settle();
    palinex.must_see(QUESTION);
    installed_nothing(&mut palinex, &done);
}

#[test]
fn the_tray_can_look_for_a_new_version() {
    let mut palinex = Palinex::open(Data::Full);
    let done = installed(&mut palinex, NEVER, Releases::Newer);
    assert!(matches!(palinex.desktop.state(), State::Starting));
    let (label, id) = tray_entry(&palinex);
    assert_eq!(label, "Check for updates");
    click_in_tray(&mut palinex, id);
    palinex.wait_for("the question", |p| p.sees(QUESTION));
    assert_eq!(done.looks(), 1);
    installed_nothing(&mut palinex, &done);
}

#[test]
fn a_copy_without_the_installer_says_that_it_cannot_update() {
    let mut palinex = Palinex::open(Data::Full);
    let (_, id) = tray_entry(&palinex);
    click_in_tray(&mut palinex, id);
    palinex.must_see("Only a copy from the installer can update itself.");
    palinex.go(Route::Settings);
    assert!(!palinex.has("switch", "Automatic updates"));
    assert!(!palinex.has("button", "Check for updates"));
}

#[test]
fn automatic_updates_are_on_at_first() {
    let mut palinex = Palinex::open(Data::Full);
    let done = installed(&mut palinex, AT_ONCE, Releases::Same);
    palinex.wait_for("the first look", |_| done.looks() == 1);
    palinex.go(Route::Settings);
    assert!(palinex.is_on("Automatic updates"));
    palinex.must_see("Palinex is up to date.");
}

#[test]
fn automatic_updates_stay_off_after_a_restart() {
    let mut palinex = Palinex::open(Data::Full);
    installed(&mut palinex, NEVER, Releases::Newer);
    palinex.go(Route::Settings);
    palinex.click("switch", "Automatic updates");
    assert!(!palinex.is_on("Automatic updates"));
    palinex.wait_for("the saved choice", |p| {
        !px_settings::updates_by_itself(&crate::desktop::load_prefs(p.prefs_file()))
    });

    let mut palinex = palinex.restart();
    let done = installed(&mut palinex, AT_ONCE, Releases::Newer);
    palinex.go(Route::Settings);
    assert!(!palinex.is_on("Automatic updates"));
    // Long enough for a look that must not come.
    std::thread::sleep(Duration::from_millis(300));
    palinex.settle();
    assert_eq!(done.looks(), 0);
    palinex.must_not_see(QUESTION);

    // On again, also after another start.
    palinex.click("switch", "Automatic updates");
    palinex.wait_for("the saved choice", |p| {
        px_settings::updates_by_itself(&crate::desktop::load_prefs(p.prefs_file()))
    });
    let mut palinex = palinex.restart();
    let done = installed(&mut palinex, AT_ONCE, Releases::Newer);
    palinex.wait_for("the question", |p| p.sees(QUESTION));
    installed_nothing(&mut palinex, &done);
}

#[test]
fn check_for_updates_works_while_automatic_updates_are_off() {
    let mut palinex = Palinex::open(Data::Full);
    let done = installed(&mut palinex, NEVER, Releases::Newer);
    palinex.go(Route::Settings);
    palinex.click("switch", "Automatic updates");
    assert!(!palinex.is_on("Automatic updates"));
    palinex.click("button", "Check for updates");
    palinex.wait_for("the question", |p| p.sees(QUESTION));
    assert_eq!(done.looks(), 1);
    installed_nothing(&mut palinex, &done);
}

#[test]
fn check_for_updates_says_what_it_found() {
    for (releases, words) in [
        (Releases::Same, "Palinex is up to date."),
        (
            Releases::NoNetwork,
            "Palinex could not look for updates: no network",
        ),
    ] {
        let mut palinex = Palinex::open(Data::Full);
        let done = installed(&mut palinex, NEVER, releases);
        palinex.click("button", "Settings");
        palinex.click("button", "Check for updates");
        palinex.wait_for("the answer", |p| {
            p.rt.state.toasts.iter().any(|toast| toast.text == words)
        });
        palinex.must_see(words);
        assert_eq!(done.looks(), 1);
        palinex.must_not_see("Update to Palinex");
    }
}
