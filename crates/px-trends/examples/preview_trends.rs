use px_trends::{TrendsState, model::Group};

fn main() {
    px_ui::preview::run(
        px_trends::view,
        &[
            ("calendar", |app| {
                app.slot_mut::<TrendsState>().picker = Some(20_770)
            }),
            ("before", |app| {
                app.set_prefs(|p| {
                    p.other.insert("trends-vs".into(), "prev".into());
                    p.range = "30d".into();
                })
            }),
            ("focus", |app| {
                let s = app.slot_mut::<TrendsState>();
                (s.show, s.numbers, s.counted) =
                    (Some((Group::Agent, "claude_code".into())), true, true);
            }),
            ("day", |app| app.set_prefs(|p| p.range = "24h".into())),
        ],
    );
}
