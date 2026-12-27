//! The window: its place on the screen, and what happens when it closes.

use std::time::Duration;

use px_ui::App;
use rune::{AppSpec, CloseResponse, Key, WindowPlacement};

use crate::memory::Place;
use crate::shell::Shell;
use crate::{bench, desktop, palette, scan, shell, tray, updates};

pub const SIZE: (f32, f32) = (1280.0, 820.0);

pub fn build(app: App, hidden: bool, place: Option<Place>) -> rune::App<App> {
    let spec = AppSpec::<App> {
        min_size: Some((420.0, 480.0)),
        setup: Some(|app, waker| app.api.mailbox.set_waker(waker)),
        poll: Some(poll),
        on_key: Some(|app, key, tx| {
            let closed =
                key.key == Key::Escape && std::mem::take(&mut app.shell_mut::<Shell>().drawer);
            closed || px_session::on_key(app, key, tx)
        }),
        ..AppSpec::without_init("Palinex", SIZE, shell::root)
    };
    let mut window = rune::App::new(spec)
        .init(move || app)
        // Our own flags are not flags of Rune.
        .args(Vec::new())
        .app_id("dev.palinex.app")
        .keep_running()
        .release_gpu_when_closed()
        .on_key_capture(|app, key, tx| {
            let opens = key.is_command('k') && !key.mods.alt;
            if opens {
                palette::open(app, tx);
            }
            opens
        })
        .on_close_request(close_request)
        .on_close(|app, _| {
            save_place(app);
            app.api.forget_all();
            app.shell_mut::<Shell>().closed = true;
            set_visible(false);
            bench::closed();
        })
        .on_visibility(|app, visible, tx| {
            set_visible(visible);
            if visible {
                shell::starts_fresh(app);
                app.shell_mut::<Shell>().closed = false;
                scan::load_status(app, tx);
            }
        })
        .on_placement(|app, place, _| {
            app.shell_mut::<Shell>().place = Some(place);
            // Save it when the window rests: the system can end us at any time.
            app.api.later(Duration::from_secs(1), move |app, _| {
                if app.shell_mut::<Shell>().place == Some(place) {
                    save_place(app);
                }
            });
            false
        })
        .on_reopen(|app, _, _| {
            app.shell_mut::<Shell>().closed = false;
            true
        })
        .on_ready(|_| tray::create());
    if let Some(p) = place {
        window = window.window_placement(WindowPlacement {
            position: (p.x, p.y),
            content_size: (p.width, p.height),
            maximized: p.maximized,
            ..Default::default()
        });
    }
    if hidden {
        window = window.windowless();
    }
    px_ui::glass::install(bench::watch(window))
}

fn set_visible(visible: bool) {
    if let Some(desktop) = desktop::get() {
        desktop.visible.send_replace(visible);
    }
}

fn poll(app: &mut App, clock: f64, tx: &mut rune::Tx) -> bool {
    if app
        .shell_mut::<Shell>()
        .leaving
        .is_some_and(|at| clock >= at)
    {
        close(app, tx);
    }
    let changed = app.poll(clock, tx) | shell::follow_route(app) | updates::act(app);
    if bench::is_on() {
        bench::poll(app, tx) | changed
    } else {
        changed
    }
}

/// Close the window, but empty it first. When a window closes, Rune forgets its
/// layout but keeps its elements (`release_hidden` in rune-runtime at fe9b5cf),
/// and then fails on the next view that has other elements. With only the root
/// left there is nothing to mix up, and a page that no one sees needs no memory.
pub fn leave(app: &mut App, tx: &mut rune::Tx) {
    const LATEST: f64 = 0.3;
    let at = tx.clock() + LATEST;
    let shell = app.shell_mut::<Shell>();
    if shell.leaving.is_some() {
        return;
    }
    (shell.closed, shell.leaving) = (true, Some(at));
    tx.instant();
    tx.after_presented(|app: &mut App, _, tx| close(app, tx));
    // A minimized window may never show that frame.
    tx.wake_after(std::time::Duration::from_secs_f64(LATEST));
}

fn close(app: &mut App, tx: &mut rune::Tx) {
    if app.shell_mut::<Shell>().leaving.take().is_some() {
        tx.close_window();
    }
}

/// The first time, say that Palinex keeps running.
fn close_request(app: &mut App, tx: &mut rune::Tx) -> CloseResponse {
    let told = desktop::get().is_none_or(|d| d.memory.get().told_about_tray);
    if told || bench::is_on() {
        leave(app, tx);
        return CloseResponse::Defer;
    }
    app.shell_mut::<Shell>().closing = true;
    CloseResponse::Defer
}

pub fn save_place(app: &mut App) {
    let (Some(desktop), Some(now)) = (desktop::get(), app.shell_mut::<Shell>().place) else {
        return;
    };
    desktop
        .memory
        .change(|m| m.window = place_to_remember(&now, m.window).or(m.window));
}

/// A minimized window has no useful place. A maximized one keeps the place that
/// it returns to.
fn place_to_remember(now: &WindowPlacement, before: Option<Place>) -> Option<Place> {
    if now.minimized {
        return None;
    }
    let of = |(x, y): (i32, i32), (width, height): (u32, u32), maximized| Place {
        x,
        y,
        width,
        height,
        maximized,
    };
    if !now.maximized {
        return Some(of(now.position, now.content_size, false));
    }
    match (now.restore, before) {
        (Some((position, size)), _) => Some(of(position, size, true)),
        (None, Some(before)) => Some(Place {
            maximized: true,
            ..before
        }),
        (None, None) => Some(of(now.position, now.content_size, true)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_maximized_window_remembers_where_it_returns_to() {
        let small = Place {
            x: 10,
            y: 20,
            width: 900,
            height: 700,
            maximized: false,
        };
        let normal = WindowPlacement {
            position: (10, 20),
            content_size: (900, 700),
            ..Default::default()
        };
        assert_eq!(place_to_remember(&normal, None), Some(small));
        let large = WindowPlacement {
            position: (0, 0),
            content_size: (1920, 1040),
            maximized: true,
            ..Default::default()
        };
        assert_eq!(
            place_to_remember(&large, Some(small)),
            Some(Place {
                maximized: true,
                ..small
            })
        );
        assert_eq!(
            place_to_remember(
                &WindowPlacement {
                    minimized: true,
                    ..large
                },
                Some(small)
            ),
            None
        );
    }
}
