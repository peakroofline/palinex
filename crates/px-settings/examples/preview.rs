use px_settings::{SettingsState, UpdateInfo, UpdateState};
use px_ui::App;

fn updates(app: &mut App) {
    app.slot_mut::<UpdateInfo>().state = UpdateState::Available {
        version: "0.4.0".into(),
        notes: "Faster start.".into(),
    };
}

fn main() {
    px_ui::preview::run(
        px_settings::view,
        &[
            ("settings", updates),
            ("remove", |app: &mut App| {
                let s = app.slot_mut::<SettingsState>();
                s.remove = Some("codex_cli".into());
                s.paths.insert("codex_cli".into());
            }),
            ("off", |app: &mut App| {
                app.api.post::<serde_json::Value>(
                    "/api/sources/codex_cli/enabled",
                    &serde_json::json!({ "enabled": false }),
                    |app, _, _| app.api.refresh(""),
                )
            }),
            ("quality", |app: &mut App| {
                app.slot_mut::<SettingsState>().quality = true
            }),
        ],
    );
}
