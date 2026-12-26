use px_home::{Detail, Group, HomeState, Metric};
use px_ui::App;

fn main() {
    px_ui::preview::run(
        px_home::view,
        &[
            ("ready", |app| app.set_prefs(|p| p.guide_hidden = true)),
            ("models", |app: &mut App| {
                app.set_prefs(|p| {
                    p.guide_hidden = true;
                    p.chart_style = "lines".into();
                });
                let s = app.slot_mut::<HomeState>();
                (s.group, s.metric, s.by_time) = (Group::Model, Metric::Tokens, true);
                s.open.insert("claude_code".into());
            }),
            ("day", |app| app.set_prefs(|p| p.range = "24h".into())),
            ("sessions", |app| {
                app.slot_mut::<HomeState>().detail = Some(Detail::Sessions)
            }),
            ("cost", |app| {
                app.slot_mut::<HomeState>().detail = Some(Detail::Cost)
            }),
        ],
    );
}
