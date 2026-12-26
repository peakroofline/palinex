//! How Palinex starts other programs.

use std::ffi::OsStr;
use std::process::Command;

/// A command that never opens a console window. The desktop app has no
/// console, and Windows gives each console program a new one then.
pub fn command(program: impl AsRef<OsStr>) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(program);
    #[cfg(windows)]
    if !has_console() {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    command
}

#[cfg(windows)]
pub fn has_console() -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetConsoleCP() -> u32;
    }
    // SAFETY: the call has no arguments, and returns 0 without a console.
    unsafe { GetConsoleCP() != 0 }
}
