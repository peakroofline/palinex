//! Starts Palinex when the user signs in to Windows.

use std::io;
use std::path::Path;

use anyhow::{Context, Result};
use winreg::enums::HKEY_CURRENT_USER;
use winreg::{RegKey, RegValue};

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
/// Task Manager writes here when the user turns a program off.
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const NAME: &str = "Palinex";

fn command() -> Result<String> {
    let program = std::env::current_exe().context("the program has no path")?;
    Ok(format!("\"{}\" --hidden", program.display()))
}

fn saved() -> io::Result<String> {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    user.open_subkey(RUN)?.get_value(NAME)
}

pub fn is_on() -> bool {
    let off_in_task_manager = || -> io::Result<bool> {
        let user = RegKey::predef(HKEY_CURRENT_USER);
        let value: RegValue = user.open_subkey(APPROVED)?.get_raw_value(NAME)?;
        // An odd number means off.
        Ok(value.bytes.first().is_some_and(|first| first % 2 == 1))
    };
    saved().is_ok() && !off_in_task_manager().unwrap_or(false)
}

pub fn set(on: bool) -> Result<()> {
    let user = RegKey::predef(HKEY_CURRENT_USER);
    let (run, _) = user.create_subkey(RUN)?;
    if on {
        run.set_value(NAME, &command()?)?;
        if let Ok((approved, _)) = user.create_subkey(APPROVED) {
            let _ = approved.delete_value(NAME);
        }
    } else if saved().is_ok() {
        run.delete_value(NAME)?;
    }
    Ok(())
}

/// The user moved the program, so the saved path leads nowhere.
pub fn follow_a_moved_program() {
    let Ok(saved) = saved() else { return };
    let path = saved.split('"').nth(1).unwrap_or(&saved);
    if !Path::new(path).is_file() {
        if let (Ok(command), Ok((run, _))) = (
            command(),
            RegKey::predef(HKEY_CURRENT_USER).create_subkey(RUN),
        ) {
            let _ = run.set_value(NAME, &command);
        }
    }
}
