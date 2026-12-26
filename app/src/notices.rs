//! Short messages, and the questions that Palinex asks by itself.

use std::rc::Rc;

use px_ui::glass::{self, Level};
use px_ui::theme::size;
use px_ui::widgets::{self, Look};
use px_ui::{ApiError, App, Theme, icons, motion};
use rune::{El, Tx, col, el, row, text};
use serde::Deserialize;

use crate::shell::Shell;
use crate::{desktop, tray, updates};

#[derive(Default, Deserialize)]
#[serde(default)]
struct Desktop {
    ask_about_sign_in: bool,
}

pub fn load(app: &App) {
    app.api
        .get("/api/app", |app, _, answer: Result<Desktop, ApiError>| {
            app.shell_mut::<Shell>().ask_sign_in = answer.is_ok_and(|a| a.ask_about_sign_in);
        });
}

fn answer_sign_in(app: &mut App, on: bool) {
    app.shell_mut::<Shell>().sign_in_busy = true;
    let body = serde_json::json!({ "start_at_sign_in": on });
    app.api.post(
        "/api/app",
        &body,
        |app, tx, answer: Result<Desktop, ApiError>| {
            let shell = app.shell_mut::<Shell>();
            shell.sign_in_busy = false;
            match answer {
                Ok(answer) => shell.ask_sign_in = answer.ask_about_sign_in,
                Err(error) => app.toast(
                    format!("{} did not save the change: {error}", system()),
                    true,
                    tx,
                ),
            }
            app.api.refresh("/api/app");
        },
    );
}

pub fn system() -> &'static str {
    if cfg!(windows) {
        "Windows"
    } else if cfg!(target_os = "macos") {
        "macOS"
    } else {
        "The system"
    }
}

pub fn view(app: &App, shell: &Shell, t: &Rc<Theme>) -> Vec<El> {
    let mut stack = col()
        .key("notices")
        .pin(None, None, Some(16.0), Some(16.0))
        .max_w(380.0)
        .gap(10.0)
        .items_end();
    if let (true, Some(version)) = (shell.ask_update, &shell.update.ready) {
        stack = stack.child(update(t, version));
    }
    if shell.ask_sign_in {
        stack = stack.child(sign_in(t, shell.sign_in_busy));
    }
    stack = stack.children(app.toasts.iter().map(|toast| {
        let (icon, ink) = if toast.bad {
            (&icons::WARNING, t.bad)
        } else {
            (&icons::CHECK, t.good)
        };
        let id = toast.id;
        glass::surface(t, Level::Floating, 12.0)
            .key(format!("toast {id}"))
            .max_w(380.0)
            .transition(motion::popover())
            .child(
                row()
                    .pl(14.0)
                    .pr(6.0)
                    .py(6.0)
                    .gap(10.0)
                    .center_y()
                    .child(icons::icon(icon, 16.0, ink))
                    .child(
                        text(toast.text.clone())
                            .font(size::BODY)
                            .color(t.text)
                            .wrap()
                            .max_w(300.0),
                    )
                    .child(widgets::icon_button(
                        t,
                        "dismiss",
                        &icons::CLOSE,
                        "Dismiss",
                        move |app, _| app.toasts.retain(|t| t.id != id),
                    )),
            )
    }));
    let mut all = vec![stack];
    if shell.closing {
        all.extend(still_running(t));
    }
    all
}

/// An update ends every Palinex of this installation, also the ones that agents
/// started, so the user chooses the moment.
fn update(t: &Theme, version: &str) -> El {
    let later = |app: &mut App, _: &mut Tx| app.shell_mut::<Shell>().ask_update = false;
    let now = |app: &mut App, tx: &mut Tx| {
        app.shell_mut::<Shell>().ask_update = false;
        crate::window::save_place(app);
        updates::restart(tx);
    };
    glass::surface(t, Level::Floating, 14.0).key("update-question").role("region").label("Update").w(360.0).transition(motion::popover())
        .child(col().w_full().padding(16.0).gap(8.0)
            .child(widgets::strong(t, format!("Update to Palinex {version}?")))
            .child(widgets::body(t, "Palinex closes, installs the update and opens again. Agents that use Palinex lose the connection until you restart them. Your data stays."))
            .child(row().gap(8.0).pt(4.0).child(widgets::button(t, "update-now", "Update now", Look::Main, now)).child(widgets::button(t, "update-later", "Later", Look::Plain, later))))
}

fn sign_in(t: &Theme, busy: bool) -> El {
    let title = if cfg!(windows) {
        "Start Palinex when you sign in to Windows?"
    } else {
        "Start Palinex when you sign in?"
    };
    let button = |key, label, look, on| {
        widgets::button(t, key, label, look, move |app, _| answer_sign_in(app, on))
            .disabled(busy)
            .opacity(if busy { 0.55 } else { 1.0 })
    };
    glass::surface(t, Level::Floating, 14.0).key("sign-in").role("region").label("Start at sign-in").w(360.0).transition(motion::popover())
        .child(col().w_full().padding(16.0).gap(8.0)
            .child(widgets::strong(t, title))
            .child(widgets::body(t, "It waits in the tray and keeps your sessions up to date. You can change this in Settings."))
            .child(row().gap(8.0).pt(4.0).child(button("sign-in-yes", "Yes, start it", Look::Main, true)).child(button("sign-in-no", "No", Look::Plain, false))))
}

/// The first close: the window goes, the engine stays.
fn still_running(t: &Theme) -> Vec<El> {
    let close = |app: &mut App, tx: &mut Tx| {
        app.shell_mut::<Shell>().closing = false;
        if let Some(desktop) = desktop::get() {
            desktop.memory.change(|m| m.told_about_tray = true);
        }
        crate::window::leave(app, tx);
    };
    let shown = tray::is_shown();
    let how = if shown {
        "Click its icon next to the clock to open it again. Right-click the icon to quit."
    } else {
        "Start Palinex again to open its window."
    };
    let mut buttons = row().w_full().justify_end().gap(8.0).pt(6.0);
    if !shown {
        buttons = buttons.child(widgets::button(
            t,
            "quit",
            "Quit Palinex",
            Look::Quiet,
            |app, tx| {
                crate::window::save_place(app);
                tx.quit()
            },
        ));
    }
    let panel = glass::surface(t, Level::Floating, 18.0)
        .key("closing")
        .role("alertdialog")
        .label("Palinex is still running")
        .w_frac(0.92)
        .max_w(440.0)
        .transition(motion::popover())
        .modal_tx(true, |app: &mut App, _: &mut Tx| {
            app.shell_mut::<Shell>().closing = false
        })
        .child(
            col()
                .w_full()
                .padding(20.0)
                .gap(10.0)
                .child(
                    widgets::heading(
                        t,
                        "Palinex is still running and keeps your sessions up to date.",
                    )
                    .wrap(),
                )
                .child(widgets::body(t, how))
                .child(
                    buttons.child(widgets::button(t, "ok", "OK", Look::Main, close).autofocus()),
                ),
        );
    vec![
        el().key("closing scrim")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .fill(t.kit.c.scrim)
            .a11y_hidden(),
        row()
            .key("closing layer")
            .absolute(0.0, 0.0)
            .w_full()
            .h_full()
            .center()
            .child(panel),
    ]
}

/// The page while the engine does not run.
pub fn stopped(t: &Theme, error: &str) -> El {
    let restart = |_: &mut App, _: &mut Tx| {
        if let Some(desktop) = desktop::get() {
            desktop.restart.notify_one()
        }
    };
    col()
        .w_full()
        .h_full()
        .center()
        .px(28.0)
        .gap(12.0)
        .role("alert")
        .child(icons::icon(&icons::WARNING, 28.0, t.bad))
        .child(widgets::title(t, "Palinex stopped"))
        .child(
            widgets::body(t, error.to_string())
                .max_w(560.0)
                .selectable(true),
        )
        .child(widgets::button(
            t,
            "restart",
            "Restart Palinex",
            Look::Main,
            restart,
        ))
}
