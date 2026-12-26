use px_doctor::{OpportunitiesState, PatternsState};
use px_ui::route::DoctorTab::{Insights, Opportunities};
use px_ui::{App, Route};

fn main() {
    px_ui::preview::run(
        px_doctor::view,
        &[
            ("fixes", |app| app.go(Route::Doctor(Default::default()))),
            ("patterns", |app| app.go(Route::Doctor(Insights))),
            ("pattern", |app: &mut App| {
                app.go(Route::Doctor(Insights));
                app.slot_mut::<PatternsState>().open = Some(1);
            }),
            ("opportunities", |app: &mut App| {
                app.go(Route::Doctor(Opportunities));
                app.slot_mut::<OpportunitiesState>().open = None;
            }),
        ],
    );
}
