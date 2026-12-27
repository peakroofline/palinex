//! Compare: run a test, read its result, keep task sets, replay commits.

mod data;
mod logic;
mod parts;
mod replay;
mod result;
mod results;
mod run;
mod sets;
mod state;

use px_ui::route::CompareTab;
use px_ui::{App, Route, Screen, Theme, tabs};
use rune::Cx;

pub use state::{Compare, Then, open_env, open_run, open_set, show_run};

pub fn view(app: &App, cx: &mut Cx<App>) -> Screen {
    let t = Theme::of(app, cx);
    let start = Compare::default();
    let state = app.slot::<Compare>().unwrap_or(&start);
    let tab = if let Route::Compare(tab) = app.route {
        tab
    } else {
        CompareTab::Run
    };
    let tabs = tabs::in_page(&t, app, cx.window_width());
    let mut screen = match tab {
        CompareTab::Run => run::view(app, state, &t, tabs),
        CompareTab::Results => results::view(app, state, &t, tabs),
        CompareTab::Sets => sets::view(app, state, &t, tabs),
        CompareTab::Replay => replay::view(app, state, &t, tabs),
    };
    screen.body = screen.body.on_mount(|app: &mut App, _| state::arrive(app));
    screen.layer.extend(run::exec_question(app, state, &t));
    screen
}

#[cfg(test)]
mod tests;
