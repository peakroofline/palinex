//! What every screen of the Rune app shares. Screens depend on this crate and
//! never on each other.

pub mod api;
pub mod app;
pub mod chart;
pub mod count;
pub mod data;
pub mod doctor;
pub mod float;
pub mod fmt;
pub mod glass;
pub mod icons;
pub mod logos;
pub mod models;
pub mod motion;
pub mod preview;
pub mod route;
pub mod tabs;
pub mod theme;
pub mod widgets;

pub use api::{Api, ApiError, Query};
pub use app::{App, Prefs, ThemeChoice};
pub use route::{Route, WorkFilter};
pub use theme::Theme;
pub use widgets::Screen;
