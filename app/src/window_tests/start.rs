//! The first start: the guide, the question about the start at sign-in, and
//! an engine that cannot start.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::atomic::Ordering;

use palinex_core::engine::lock::EngineLock;
use px_ui::Route;
use rune::tray::{TrayEvent, TrayItem};

use super::{Data, Palinex};
use crate::desktop::State;
use crate::{desktop, tray};

const GUIDE: &str = "How to use Palinex";
const SIGN_IN: &str = "Start Palinex when you sign in";

#[test]
fn the_guide_shows_until_the_user_hides_it() {
    for data in [Data::Empty, Data::Full] {
        let mut palinex = Palinex::open(data);
        palinex.must_see(GUIDE);
        palinex.click("button", "Hide the guide");
        palinex.must_not_see(GUIDE);
        palinex.must_see("Guide hidden. You can show it again in Settings.");
        palinex.wait_for("the saved choice", |p| {
            desktop::load_prefs(p.prefs_file()).guide_hidden
        });

        let mut palinex = palinex.restart();
        palinex.must_not_see(GUIDE);
        palinex.go(Route::Settings);
        assert!(!palinex.is_on("Guide on Home"));
        palinex.click("switch", "Guide on Home");
        palinex.go(Route::Home);
        palinex.must_see(GUIDE);
    }
}

fn asks_about_sign_in() -> Palinex {
    let palinex = Palinex::open_with(Data::Full, |_, sign_in| {
        sign_in.asks.store(true, Ordering::Relaxed)
    });
    palinex.must_see(SIGN_IN);
    assert!(palinex.calls.sent("POST /api/app").is_empty());
    assert!(!palinex.sign_in.on.load(Ordering::Relaxed));
    palinex
}

#[test]
fn yes_starts_palinex_at_sign_in() {
    let mut palinex = asks_about_sign_in();
    palinex.click("button", "Yes, start it");
    palinex.must_not_see(SIGN_IN);
    assert!(palinex.sign_in.on.load(Ordering::Relaxed));
    palinex.go(Route::Settings);
    assert!(palinex.is_on("Start at sign-in"));
}

#[test]
fn no_leaves_the_start_at_sign_in_off() {
    let mut palinex = asks_about_sign_in();
    palinex.click("button", "No");
    palinex.must_not_see(SIGN_IN);
    assert!(!palinex.sign_in.on.load(Ordering::Relaxed));
    let sent = palinex.calls.sent("POST /api/app");
    assert_eq!(sent, [serde_json::json!({ "start_at_sign_in": false })]);
}

#[test]
fn an_answer_that_was_not_saved_keeps_the_question() {
    let mut palinex = asks_about_sign_in();
    palinex.sign_in.fails.store(true, Ordering::Relaxed);
    palinex.click("button", "Yes, start it");
    palinex.must_see("did not save the change: Access is denied.");
    palinex.must_see(SIGN_IN);
    palinex.sign_in.fails.store(false, Ordering::Relaxed);
    palinex.click("button", "Yes, start it");
    palinex.must_not_see(SIGN_IN);
    assert!(palinex.sign_in.on.load(Ordering::Relaxed));
}

#[test]
fn nobody_asks_about_sign_in_a_second_time() {
    let palinex = Palinex::open(Data::Full);
    palinex.must_not_see(SIGN_IN);
}

/// An earlier Palinex without a window: it holds the database, and it answers
/// 404 to the request for a window.
fn palinex_without_a_window() -> EngineLock {
    let database = palinex_core::database::default_db_path().unwrap();
    std::fs::create_dir_all(database.parent().unwrap()).unwrap();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mut lock = EngineLock::take(&database).expect("no other engine runs");
    lock.set_port(listener.local_addr().unwrap().port());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 512]);
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\n\r\n");
        }
    });
    lock
}

/// This one runs the real start of the engine, on a new database.
#[test]
fn an_earlier_palinex_without_a_window_stops_the_start() {
    let mut palinex = Palinex::waiting();
    let earlier = palinex_without_a_window();
    let desktop = palinex.desktop;
    let engine = tokio::runtime::Runtime::new().unwrap();
    engine.spawn(desktop::keep_engine(desktop));
    palinex.engine = Some(engine);
    palinex.wait_for("the error", |p| p.sees("Palinex stopped"));
    palinex.must_see("Another Palinex runs without a window, for example `palinex serve` of an earlier version. Stop it, then try again.");
    assert!(!palinex.quits());
    let menu = tray::menu(&desktop.state(), false, false, Default::default());
    assert!(menu.iter().any(|item| matches!(item,
        TrayItem::Action { label, .. } if label.starts_with("Stopped: Another Palinex runs"))));

    // Still there: the same message comes back.
    palinex.click("button", "Restart Palinex");
    palinex.wait_for("another try", |p| p.sees("Palinex stopped"));
    // Gone: the tray can start the engine too.
    drop(earlier);
    tray::on_event(desktop, TrayEvent::Menu("restart".into()));
    palinex.wait_for("the engine", |p| {
        matches!(desktop.state(), State::Running(_)) && !p.sees("Palinex stopped")
    });
    palinex.wait_for("Home", |p| p.sees("No agent history found yet"));
    palinex.must_see(GUIDE);
}
