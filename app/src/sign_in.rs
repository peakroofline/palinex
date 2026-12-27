//! Starts Palinex, without a window, when the user signs in.

use anyhow::Result;
use rune::login_item::{self, LoginItemOptions, LoginItemStatus};

/// Not the name of the earlier app, so both can be installed.
const ID: &str = "dev.palinex.app";
/// Palinex 0.3.1 and earlier used this name.
#[cfg(windows)]
const EARLIER_ID: &str = "Palinex";

fn options() -> LoginItemOptions {
    LoginItemOptions::new()
        .app_id(ID)
        .display_name("Palinex")
        .arg("--hidden")
}

/// These calls read files or the registry, so keep them off the UI thread.
pub fn is_on() -> bool {
    login_item::status_with(&options()).is_enabled()
}

pub fn can_be_on() -> bool {
    !matches!(
        login_item::status_with(&options()),
        LoginItemStatus::Unsupported | LoginItemStatus::NotFound
    )
}

pub fn set(on: bool) -> Result<()> {
    let status = login_item::set_enabled_with(on, &options())?;
    if on && status == LoginItemStatus::RequiresApproval {
        let _ = login_item::open_settings();
        anyhow::bail!("Allow Palinex in the system settings for apps that start at sign-in.");
    }
    Ok(())
}

/// The user moved the program, so the saved path leads nowhere.
pub fn follow_a_moved_program() {
    // A measurement leaves the settings of this computer alone.
    if std::env::var_os("PALINEX_BENCH").is_some() {
        return;
    }
    #[cfg(windows)]
    let was_on = crate::updates::is_installed() && take_over_from_the_earlier_app();
    #[cfg(not(windows))]
    let was_on = false;
    if was_on || is_on() {
        let _ = set(true);
    }
}

/// Without this, the earlier app starts first at each sign-in, and this one
/// only opens its window. True when the earlier app was on.
#[cfg(windows)]
fn take_over_from_the_earlier_app() -> bool {
    let earlier = LoginItemOptions::new().app_id(EARLIER_ID);
    login_item::status_with(&earlier).is_enabled() && login_item::disable_with(&earlier).is_ok()
}
