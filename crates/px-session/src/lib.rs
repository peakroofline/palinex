//! One session: its facts, the raven-1 evaluation and the transcript, with the
//! list of sessions beside it.

mod calls;
mod events;
mod find;
mod header;
mod list;
mod raven;
mod state;
mod transcript;

use std::rc::Rc;

use px_ui::route::SessionJump;
use px_ui::{App, Route, Screen, Theme, widgets};
use rune::{Cx, El, Key, KeyEvent, Tx, col, el, row};
use serde::Deserialize;

/// The part of `/api/status` that this page reads.
#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct Status {
    pub sources: Vec<Source>,
    pub openrouter_configured: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct Source {
    pub name: String,
    pub display_name: String,
}

impl Status {
    pub fn label(&self, source: &str) -> String {
        self.sources
            .iter()
            .find(|s| s.name == source && !s.display_name.is_empty())
            .map_or_else(|| source.to_string(), |s| s.display_name.clone())
    }
}

/// Keys of this page. The shell calls it when nothing has the focus.
pub fn on_key(app: &mut App, event: &KeyEvent, tx: &mut Tx) -> bool {
    let Route::Session(id) = app.route.clone() else {
        return false;
    };
    if event.is_command('f') {
        tx.focus("find", false);
        return true;
    }
    match event.key {
        Key::Escape if state::get(app, &id).is_some_and(|t| !t.find.edit.text.is_empty()) => {
            find::clear(app, &id)
        }
        _ => return false,
    }
    true
}

pub fn view(app: &App, cx: &mut Cx<App>) -> Screen {
    let t = Theme::of(app, cx);
    let Route::Session(id) = &app.route else {
        return el().into();
    };
    let head = app.query::<events::Part>(&state::head_path(id));
    let known = state::get(app, id);
    let jump = app.slot::<SessionJump>().is_some_and(|j| j.0.is_some());
    let own = id.clone();
    if known.is_none() || jump {
        app.api
            .mailbox
            .send(move |app, tx| state::open(app, &own, tx));
    } else if head
        .data
        .as_ref()
        .zip(known)
        .is_some_and(|(head, t)| state::needs_grow(t, head))
    {
        app.api.mailbox.send(move |app, _| state::grow(app, &own));
    }
    let mut layer = Vec::new();
    let detail = match known {
        Some(s) if s.is_ready() => transcript::view(app, &t, s),
        Some(s) if s.error.is_some() => problem(
            &t,
            id,
            &s.error
                .as_ref()
                .map(|e| e.message.clone())
                .unwrap_or_default(),
        ),
        _ => loading(&t),
    };
    let mut body = row()
        .key("session")
        .w_full()
        .h_full()
        .min_h(0.0)
        .on_key_preview(|app: &mut App, e: &KeyEvent, tx| on_key(app, e, tx));
    if cx.window_size().0 >= 1000.0 {
        body = body.child(list::view(app, &t, id, &mut layer));
    }
    Screen {
        body: body.child(detail),
        layer,
    }
}

fn loading(t: &Rc<Theme>) -> El {
    col()
        .key("loading")
        .grow(1.0)
        .w(0.0)
        .px(22.0)
        .pt(72.0)
        .gap(14.0)
        .child(widgets::skeleton(t, 380.0, 20.0))
        .child(widgets::skeleton(t, 520.0, 12.0))
        .child(widgets::skeleton(t, 420.0, 30.0))
        .child(el().h(6.0))
        .child(widgets::card_loading(t, 92.0))
        .children((0..9).map(|n| widgets::skeleton(t, 300.0 + 40.0 * (n % 4) as f32, 14.0)))
}

fn problem(t: &Rc<Theme>, id: &str, message: &str) -> El {
    let id = id.to_string();
    col()
        .key("problem")
        .grow(1.0)
        .w(0.0)
        .px(22.0)
        .pt(72.0)
        .child(widgets::empty(
            t,
            "Could not load this session",
            message,
            Some(widgets::button(
                t,
                "retry",
                "Try again",
                widgets::Look::Main,
                move |app, _| state::load_first(app, &id),
            )),
        ))
}
