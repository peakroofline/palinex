//! The icon next to the clock. It follows the engine and the updates.

use std::sync::Mutex;

use rune::tray::{Tray, TrayEvent, TrayIcon, TrayItem, TraySpec};

use crate::desktop::{self, Desktop, State};
use crate::{notices, scan, sign_in, updates};

static TRAY: Mutex<Option<Tray>> = Mutex::new(None);

/// macOS allows this only on the main thread.
pub fn create() {
    let Some(desktop) = desktop::get() else {
        return;
    };
    let mut tray = TRAY.lock().unwrap();
    if tray.is_some() {
        return;
    }
    let Some(icon) = TrayIcon::from_png(largest_icon()).ok() else {
        return;
    };
    let spec = TraySpec::new("dev.palinex.app", "Palinex", icon)
        .tooltip("Palinex is starting")
        .menu(Vec::new());
    match Tray::new(spec, move |event| on_event(desktop, event)) {
        Ok(new) => *tray = Some(new),
        Err(error) => {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| eprintln!("Palinex has no tray icon: {error}"));
        }
    }
    drop(tray);
    refresh();
}

/// Some desktops on Linux have no place for the icon.
pub fn is_shown() -> bool {
    TRAY.lock()
        .unwrap()
        .as_ref()
        .is_some_and(|tray| tray.host_shown() != Some(false))
}

/// Draw the menu for the state of now. It asks the system about the start at
/// sign-in, so it works on its own thread.
pub fn refresh() {
    let Some(desktop) = desktop::get() else {
        return;
    };
    std::thread::spawn(move || {
        let on = sign_in::is_on();
        let tray = TRAY.lock().unwrap();
        if let Some(tray) = tray.as_ref() {
            let state = desktop.state();
            let paused = desktop.writer().is_some_and(|w| w.is_paused());
            tray.set_tooltip(match &state {
                State::Starting => "Palinex is starting",
                State::Failed(_) => "Palinex stopped",
                State::Running(_) if paused => "Palinex: scanning is paused",
                State::Running(_) => "Palinex",
            });
            tray.set_menu(menu(&state, paused, on, updates::state()));
        }
    });
}

pub fn menu(
    state: &State,
    paused: bool,
    at_sign_in: bool,
    update: updates::Update,
) -> Vec<TrayItem> {
    let runs = matches!(state, State::Running(_));
    let mut menu = match state {
        State::Failed(error) => {
            let error: String = error.chars().take(80).collect();
            vec![
                TrayItem::action("error", format!("Stopped: {error}")).enabled(false),
                TrayItem::action("restart", "Restart Palinex"),
            ]
        }
        _ => vec![
            TrayItem::action("open", "Open Palinex"),
            TrayItem::Separator,
            TrayItem::action("scan", "Scan now").enabled(runs),
            TrayItem::action(
                "pause",
                if paused {
                    "Resume scanning"
                } else {
                    "Pause scanning"
                },
            )
            .enabled(runs),
        ],
    };
    menu.extend([
        TrayItem::Separator,
        TrayItem::check("sign-in", "Start at sign-in", at_sign_in),
        match update.ready {
            Some(version) => TrayItem::action("update", format!("Update to {version}…")),
            None => TrayItem::action(
                "check",
                if update.busy {
                    "Checking for updates…"
                } else {
                    "Check for updates"
                },
            )
            .enabled(!update.busy),
        },
        TrayItem::Separator,
        TrayItem::action("quit", "Quit"),
    ]);
    menu
}

pub fn on_event(desktop: &'static Desktop, event: TrayEvent) {
    match event {
        TrayEvent::Activate { token: Some(token) } => desktop.window.activate(token),
        TrayEvent::Activate { token: None } => desktop.window.open(),
        TrayEvent::Menu(id) => match id.as_str() {
            "open" => desktop.window.open(),
            "restart" => desktop.restart.notify_one(),
            "scan" => {
                if let Some(writer) = desktop.writer() {
                    writer.check();
                    desktop.mailbox.send(scan::load_status);
                }
            }
            "pause" => {
                if let Some(writer) = desktop.writer() {
                    writer.pause(!writer.is_paused());
                    refresh();
                }
            }
            "sign-in" => drop(std::thread::spawn(move || {
                if let Err(error) = sign_in::set(!sign_in::is_on()) {
                    desktop.mailbox.send(move |app, tx| {
                        app.toast(
                            format!(
                                "{} did not save the change: {error}",
                                px_ui::fmt::system_name()
                            ),
                            true,
                            tx,
                        )
                    });
                }
                desktop.memory.change(|m| m.asked_about_sign_in = true);
                desktop.mailbox.send(|app, _| {
                    notices::load(app);
                    app.api.refresh("/api/app");
                });
                refresh();
            })),
            "check" => {
                updates::check();
                desktop.window.open();
            }
            "update" => {
                desktop.mailbox.send(|app, _| updates::ask(app));
                desktop.window.open();
            }
            "quit" => {
                desktop
                    .mailbox
                    .send(|app, _| crate::window::save_place(app));
                desktop.window.quit();
            }
            _ => {}
        },
        _ => {}
    }
}

/// An `.ico` file holds one PNG for each size.
fn largest_icon() -> &'static [u8] {
    static ICO: &[u8] = include_bytes!("../../crates/px-ui/assets/icon.ico");
    let number = |at: usize| u32::from_le_bytes(ICO[at..at + 4].try_into().unwrap()) as usize;
    let count = usize::from(ICO[4]);
    // 64 pixels: enough for every tray, and small to send.
    let entry = (0..count)
        .map(|i| 6 + i * 16)
        .find(|&at| ICO[at] == 64)
        .unwrap_or(6);
    let (size, start) = (number(entry + 8), number(entry + 12));
    &ICO[start..start + size]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_is_a_picture() {
        assert!(largest_icon().starts_with(b"\x89PNG"));
    }

    #[test]
    fn after_an_error_the_tray_offers_a_restart() {
        let text = format!(
            "{:?}",
            menu(
                &State::Failed("no disk".into()),
                false,
                false,
                Default::default()
            )
        );
        assert!(
            text.contains("Stopped: no disk")
                && text.contains("Restart Palinex")
                && !text.contains("Scan now"),
            "{text}"
        );
        let ready = updates::Update {
            ready: Some("2.0.0".into()),
            ..Default::default()
        };
        assert!(
            format!("{:?}", menu(&State::Starting, true, true, ready)).contains("Update to 2.0.0")
        );
    }
}
