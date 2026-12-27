//! Projects: find them, see where work stopped, hand it to another agent and
//! write context files.

mod context;
mod handoff;
mod home;
mod overview;
mod project;
mod search;
mod sessions;
mod side;
mod state;
mod words;

use px_ui::widgets::Screen;
use px_ui::{App, Route, Theme, WorkFilter};
use rune::{Cx, col, el, row};

pub fn view(app: &App, cx: &mut Cx<App>) -> Screen {
    let t = Theme::of(app, cx);
    let Route::Work { project, tab } = app.route else {
        return el().into();
    };
    let none = WorkFilter::default();
    let filter = app.slot::<WorkFilter>().unwrap_or(&none);
    let blank = state::Work::default();
    let w = app.slot::<state::Work>().unwrap_or(&blank);
    if w.applied != *filter {
        app.api.mailbox.send(|app, _| state::take_filter(app));
    }
    let mut layer = Vec::new();
    let wide = cx.window_size().0 >= 1000.0;
    let searching = !filter.is_empty();
    let main = match project {
        _ if searching => Some(search::view(app, &t, filter)),
        Some(id) => Some(project::view(app, &t, w, id, tab, &mut layer)),
        None if wide => Some(home::view(app, &t, w)),
        None => None,
    };
    let body =
        if wide {
            row()
                .child(side::view(app, &t, w, filter, project, false, &mut layer).w(340.0))
                .child(main.unwrap_or_else(el).h_full())
        } else if searching {
            col()
                .child(side::view(app, &t, w, filter, project, true, &mut layer).w_full())
                .child(main.unwrap_or_else(el).w_full())
        } else {
            // One of the two: the list, or a project with a way back.
            row().child(main.unwrap_or_else(|| {
                side::view(app, &t, w, filter, project, false, &mut layer).w_full()
            }))
        };
    Screen {
        body: body.key("work").w_full().h_full().min_h(0.0),
        layer,
    }
}
