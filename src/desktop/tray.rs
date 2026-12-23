//! The icon next to the clock and its menu.

use std::sync::atomic::Ordering;

use tauri::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};

use super::{sign_in, window, Controls, Desktop, State};
use crate::engine::app::DesktopApp;

const ID: &str = "palinex";
const RELEASES: &str = "https://github.com/peakroofline/palinex/releases";

pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let mut tray = TrayIconBuilder::with_id(ID)
        .menu(&menu(app)?)
        .tooltip(tooltip(app))
        .show_menu_on_left_click(false)
        .on_menu_event(on_menu)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                window::open(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(())
}

/// Show the current state in the menu and the tooltip.
pub fn refresh(app: &AppHandle) {
    if let (Some(tray), Ok(menu)) = (app.tray_by_id(ID), menu(app)) {
        let _ = tray.set_menu(Some(menu));
        let _ = tray.set_tooltip(Some(tooltip(app)));
    }
}

fn is_paused(app: &AppHandle) -> bool {
    let writer = app.state::<Desktop>().writer();
    writer.is_some_and(|writer| writer.is_paused())
}

fn tooltip(app: &AppHandle) -> &'static str {
    match &*app.state::<Desktop>().state.lock().unwrap() {
        State::Starting => "Palinex is starting",
        State::Running { writer, .. } if writer.is_paused() => "Palinex: scanning is paused",
        State::Running { .. } => "Palinex",
        State::Failed(_) => "Palinex stopped",
    }
}

fn menu(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    let item = |id: &str, text: &str, enabled: bool| {
        MenuItem::with_id(app, id, text, enabled, None::<&str>)
    };
    let menu = Menu::new(app)?;
    let line = || PredefinedMenuItem::separator(app);
    let error = match &*app.state::<Desktop>().state.lock().unwrap() {
        State::Failed(error) => Some(error.clone()),
        _ => None,
    };
    if let Some(error) = error {
        let start: String = error
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(80)
            .collect();
        menu.append(&item("error", &format!("Stopped: {start}"), false)?)?;
        menu.append(&item("restart", "Restart Palinex", true)?)?;
    } else {
        let running = app.state::<Desktop>().url().is_some();
        let pause = match is_paused(app) {
            true => "Resume scanning",
            false => "Pause scanning",
        };
        menu.append(&item("open", "Open Palinex", true)?)?;
        menu.append(&line()?)?;
        menu.append(&item("scan", "Scan now", running)?)?;
        menu.append(&item("pause", pause, running)?)?;
    }
    menu.append(&line()?)?;
    menu.append(&CheckMenuItem::with_id(
        app,
        "sign-in",
        "Start at sign-in",
        true,
        sign_in::is_on(),
        None::<&str>,
    )?)?;
    menu.append(&item("updates", "Check for updates", true)?)?;
    menu.append(&line()?)?;
    menu.append(&item("quit", "Quit", true)?)?;
    Ok(menu)
}

fn on_menu(app: &AppHandle, event: MenuEvent) {
    let desktop = app.state::<Desktop>();
    match event.id().as_ref() {
        "open" => window::open(app),
        "scan" => {
            if let Some(writer) = desktop.writer() {
                writer.check();
            }
        }
        "pause" => {
            if let Some(writer) = desktop.writer() {
                writer.pause(!writer.is_paused());
                refresh(app);
            }
        }
        "sign-in" => {
            if let Err(e) = Controls(app.clone()).set_start_at_sign_in(!sign_in::is_on()) {
                refresh(app);
                super::show_message(&format!("Windows did not save the change.\n\n{e}"), true);
            }
        }
        "updates" => {
            let _ = webbrowser::open(RELEASES);
        }
        "restart" => {
            desktop.window_wanted.store(true, Ordering::Relaxed);
            desktop.restart.notify_one();
        }
        "quit" => super::quit(app),
        _ => {}
    }
}
