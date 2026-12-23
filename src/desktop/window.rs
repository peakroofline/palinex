//! The window that shows the dashboard. It is a page like in a browser: it
//! gets no access to the app.

use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tauri::webview::{DownloadEvent, NewWindowResponse, PageLoadEvent};
use tauri::{
    AppHandle, Manager, PhysicalPosition, PhysicalSize, Url, WebviewUrl, WebviewWindow,
    WebviewWindowBuilder, Window, WindowEvent,
};

use super::memory::Place;
use super::Desktop;

const LABEL: &str = "main";

/// Show the window, or open it when the engine is ready.
pub fn open(app: &AppHandle) {
    let app = app.clone();
    // Windows cannot make a window inside the handler of an event.
    std::thread::spawn(move || {
        if let Some(window) = app.get_webview_window(LABEL) {
            let _ = window.unminimize();
            show(&window);
            return;
        }
        let desktop = app.state::<Desktop>();
        let Some(url) = desktop.url().and_then(|url| url.parse().ok()) else {
            desktop.window_wanted.store(true, Ordering::Relaxed);
            return;
        };
        // A second click while the window opens fails here, without an effect.
        if let Ok(window) = build(&app, url) {
            // The window shows itself when the page is ready. Do not wait
            // forever for that.
            std::thread::sleep(Duration::from_secs(4));
            if !window.is_visible().unwrap_or(true) {
                show(&window);
            }
        }
    });
}

fn show(window: &WebviewWindow) {
    let _ = window.show();
    let _ = window.set_focus();
}

fn build(app: &AppHandle, url: Url) -> tauri::Result<WebviewWindow> {
    let memory = &app.state::<Desktop>().memory;
    let home = url.origin();
    let new_window = (app.clone(), home.clone());
    let window = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::External(url))
        .title("Palinex")
        .inner_size(1280.0, 820.0)
        .min_inner_size(420.0, 480.0)
        .center()
        .visible(false)
        .data_directory(memory.folder.join("webview"))
        .zoom_hotkeys_enabled(true)
        .disable_drag_drop_handler()
        .on_navigation(move |url| {
            let stays = url.origin() == home || url.scheme() == "about";
            if !stays {
                open_in_browser(url);
            }
            stays
        })
        .on_new_window(move |url, _| {
            let (app, home) = &new_window;
            // Only the exports open a new page. They become a download.
            match (url.origin() == *home, app.get_webview_window(LABEL)) {
                (true, Some(window)) => {
                    std::thread::spawn(move || window.navigate(url));
                }
                (true, None) => {}
                (false, _) => open_in_browser(&url),
            }
            NewWindowResponse::Deny
        })
        .on_download(|_, event| {
            match event {
                DownloadEvent::Finished {
                    path: Some(path),
                    success: true,
                    ..
                } => show_in_explorer(&path),
                DownloadEvent::Finished { .. } => {
                    super::show_message("The file was not saved.", true);
                }
                _ => {}
            }
            true
        })
        .on_page_load(|window, page| {
            if page.event() == PageLoadEvent::Finished && !window.is_visible().unwrap_or(true) {
                show(&window);
            }
        })
        .build()?;
    if let Some(place) = memory.get().window.filter(|p| is_on_a_screen(&window, p)) {
        let _ = window.set_position(PhysicalPosition::new(place.x, place.y));
        let _ = window.set_size(PhysicalSize::new(place.width, place.height));
        if place.maximized {
            let _ = window.maximize();
        }
    }
    Ok(window)
}

/// Links come from logs, so only web addresses open.
fn open_in_browser(url: &Url) {
    if ["http", "https"].contains(&url.scheme()) {
        let _ = webbrowser::open(url.as_str());
    }
}

/// The window has no list of downloads, so show where the file is.
fn show_in_explorer(file: &Path) {
    // Explorer reads quotes in its own way.
    let _ = Command::new("explorer")
        .raw_arg(format!("/select,\"{}\"", file.display()))
        .spawn();
}

/// The user can remove a screen between two starts.
fn is_on_a_screen(window: &WebviewWindow, place: &Place) -> bool {
    let middle = i64::from(place.x) + i64::from(place.width / 2);
    let top = i64::from(place.y) + 20;
    let inside = |at: i64, start: i32, size: u32| {
        (i64::from(start)..i64::from(start) + i64::from(size)).contains(&at)
    };
    window.available_monitors().is_ok_and(|screens| {
        screens.iter().any(|screen| {
            inside(middle, screen.position().x, screen.size().width)
                && inside(top, screen.position().y, screen.size().height)
        })
    })
}

fn remember_place(window: &Window) {
    if window.is_minimized().unwrap_or(true) {
        return;
    }
    let maximized = window.is_maximized().unwrap_or(false);
    let (Ok(position), Ok(size)) = (window.outer_position(), window.inner_size()) else {
        return;
    };
    window.state::<Desktop>().memory.change(|memory| {
        memory.window = match memory.window {
            // Keep the size that the window gets back after this.
            Some(place) if maximized => Some(Place { maximized, ..place }),
            _ if maximized => None,
            _ => Some(Place {
                x: position.x,
                y: position.y,
                width: size.width,
                height: size.height,
                maximized,
            }),
        };
    });
}

pub fn on_event(window: &Window, event: &WindowEvent) {
    if let WindowEvent::CloseRequested { .. } = event {
        remember_place(window);
        let memory = &window.state::<Desktop>().memory;
        if !memory.get().told_about_tray {
            memory.change(|m| m.told_about_tray = true);
            super::show_message(
                "Palinex is still running and keeps your sessions up to date.\n\n\
                 Click its icon next to the clock to open it again. Right-click the icon to quit.",
                false,
            );
        }
    }
}

/// `false` when no window is open.
pub fn close(app: &AppHandle) -> bool {
    let Some(window) = app.get_webview_window(LABEL) else {
        return false;
    };
    remember_place(&window.as_ref().window());
    window.destroy().is_ok()
}
