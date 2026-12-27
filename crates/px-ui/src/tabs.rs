//! The tabs of Compare and Doctor. They stand in the middle of the top bar.
//! When the bar has no room for them, the page shows them itself.

use rune::El;

use crate::app::App;
use crate::route::{CompareTab, DoctorTab, Route};
use crate::theme::Theme;
use crate::widgets;

/// Up to this width the sidebar is a drawer.
pub const NARROW: f32 = 760.0;
/// Room for the name of the page, the longest tabs and the buttons.
const ROOM: f32 = 900.0;

/// The top bar has room for the tabs.
pub fn in_top_bar(app: &App, window_width: f32) -> bool {
    let sidebar = if app.prefs.sidebar_collapsed {
        48.0
    } else {
        208.0
    };
    window_width - sidebar >= ROOM
}

/// The tabs of this page, or `None` when it has none.
pub fn view(t: &Theme, route: &Route) -> Option<El> {
    const COMPARE: [CompareTab; 4] = [
        CompareTab::Run,
        CompareTab::Results,
        CompareTab::Sets,
        CompareTab::Replay,
    ];
    const DOCTOR: [DoctorTab; 3] = [
        DoctorTab::Fixes,
        DoctorTab::Insights,
        DoctorTab::Opportunities,
    ];
    match route {
        Route::Compare(tab) => Some(widgets::segmented(
            t,
            "compare tabs",
            &["Run a test", "Results", "Task sets", "Commit replay"],
            *tab as usize,
            |app, i, _| app.go(Route::Compare(COMPARE[i])),
        )),
        Route::Doctor(tab) => Some(widgets::segmented(
            t,
            "doctor tabs",
            &["Fixes", "Patterns", "Opportunities"],
            *tab as usize,
            |app, i, _| app.go(Route::Doctor(DOCTOR[i])),
        )),
        _ => None,
    }
}

/// The first row of the page, only when the top bar has no room.
pub fn in_page(t: &Theme, app: &App, window_width: f32) -> Option<El> {
    if in_top_bar(app, window_width) {
        return None;
    }
    Some(rune::row().w_full().child(view(t, &app.route)?))
}
