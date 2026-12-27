//! Palinex: the desktop app, and every terminal command of `palinex`.

mod bench;
mod bench_top;
mod desktop;
mod first;
mod memory;
mod notices;
mod palette;
mod scan;
mod shell;
mod sidebar;
mod sign_in;
mod topbar;
mod tray;
mod updates;
mod window;
#[cfg(test)]
mod window_tests;

use anyhow::Result;

fn main() -> Result<()> {
    // An installer or updater can start the program only to run one of these.
    updates::run_hooks();
    bench::start();
    let args: Vec<String> = std::env::args().skip(1).collect();
    if opens_the_app(&args, has_screen()) {
        desktop::run(&args)
    } else {
        palinex_core::run_cli(args)
    }
}

/// Without a screen, a plain start says so and names the terminal commands.
fn opens_the_app(args: &[String], has_screen: bool) -> bool {
    let asks = args
        .iter()
        .any(|a| ["--help", "-h", "--version", "-V"].contains(&a.as_str()));
    !asks && has_screen && palinex_core::wants_app(args)
}

fn has_screen() -> bool {
    let is_set = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    !cfg!(target_os = "linux") || is_set("DISPLAY") || is_set("WAYLAND_DISPLAY")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_start_opens_the_app() {
        let opens = |args: &str, screen| {
            opens_the_app(
                &args
                    .split_whitespace()
                    .map(str::to_string)
                    .collect::<Vec<_>>(),
                screen,
            )
        };
        for args in ["", "--hidden", "--no-scan"] {
            assert!(opens(args, true), "{args}");
            assert!(!opens(args, false), "{args}");
        }
        for args in [
            "serve",
            "--port 8500 serve",
            "--no-open",
            "--demo",
            "mcp",
            "scan --background",
            "recall words",
            "--version",
            "--hidden -h",
        ] {
            assert!(!opens(args, true), "{args}");
        }
    }
}
