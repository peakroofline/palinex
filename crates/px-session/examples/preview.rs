//! `--scene calls|open|find|long|jump`. `long` needs the session that
//! `examples/long_session.py` adds to a copy of the seed database.
use px_ui::route::SessionJump;
use px_ui::{App, Route};

fn show(app: &mut App, id: &str) {
    app.route = Route::Session(id.into());
}

fn main() {
    px_ui::preview::run(
        px_session::view,
        &[
            ("calls", |app| show(app, "seed:claude_code:01")),
            ("long", |app| show(app, "synthetic:long")),
            ("jump", |app| {
                show(app, "synthetic:long");
                app.slot_mut::<SessionJump>().0 = Some(4000);
            }),
        ],
    );
}
