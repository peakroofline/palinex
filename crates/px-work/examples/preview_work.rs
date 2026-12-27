//! `--scene home|project|handoff|context|sessions|search|filtered`
use px_ui::route::WorkTab;
use px_ui::{App, Route, WorkFilter};

fn show(app: &mut App, project: Option<i64>, tab: WorkTab) {
    app.route = Route::Work { project, tab };
}

fn main() {
    px_ui::preview::run(
        px_work::view,
        &[
            ("home", |app| show(app, None, WorkTab::Overview)),
            ("project", |app| show(app, Some(1), WorkTab::Overview)),
            ("handoff", |app| show(app, Some(1), WorkTab::Handoff)),
            ("context", |app| show(app, Some(1), WorkTab::Context)),
            ("sessions", |app| show(app, Some(1), WorkTab::Sessions)),
            ("search", |app| {
                app.go_work(WorkFilter {
                    q: "retry".into(),
                    ..WorkFilter::default()
                })
            }),
            ("filtered", |app| {
                app.go_work(WorkFilter {
                    agent: Some("claude_code".into()),
                    from: Some("2026-01-31".into()),
                    ..WorkFilter::default()
                })
            }),
        ],
    );
}
