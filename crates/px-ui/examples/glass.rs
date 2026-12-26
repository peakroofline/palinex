//! Glass over colourful content, for pictures:
//! `PALINEX_DB_PATH=seed.db cargo run -p px-ui --example glass -- --snap out.png --size 1280x820 --scale 2`
//! `PX_THEME=light`, `PX_GLASS=off`, and `PX_MENU=open` start in that state. The button "menu" opens the menu.

use std::path::Path;

use px_ui::glass::{self, Level};
use px_ui::theme::{Theme, size};
use px_ui::{App, ThemeChoice, icons, motion, preview, widgets};
use rune::{AppSpec, Color, Cx, El, col, el, row, text};

#[derive(Default)]
struct Demo {
    menu: bool,
    tab: usize,
}

fn main() {
    glass::install(rune::App::new(AppSpec::<App> {
        ..AppSpec::new("Glass", (1280.0, 820.0), init, view)
    }))
    .run();
}

fn init() -> App {
    let path = std::env::var("PALINEX_DB_PATH").expect("PALINEX_DB_PATH names the test database");
    let mut app = preview::app(Path::new(&path));
    app.prefs.theme = if std::env::var("PX_THEME").as_deref() == Ok("light") {
        ThemeChoice::Light
    } else {
        ThemeChoice::Dark
    };
    app.prefs.glass = std::env::var("PX_GLASS").as_deref() != Ok("off");
    app.slot_mut::<Demo>().menu = std::env::var("PX_MENU").as_deref() == Ok("open");
    app
}

/// Stripes, words and strong colours: hard for glass, and easy to see bend.
fn content(t: &Theme) -> El {
    let card = |at: usize| {
        let color = t.chart[at % 6];
        let mut bars = row().w_full().h(74.0).items_end().gap(5.0);
        for i in 0..18 {
            bars = bars.child(
                el().grow(1.0)
                    .h(12.0 + ((i * 7 + at * 5) % 13) as f32 * 4.5)
                    .radius(2.0)
                    .fill(color),
            );
        }
        col()
            .grow(1.0)
            .w(0.0)
            .gap(10.0)
            .padding(16.0)
            .radius(14.0)
            .fill(t.surface)
            .border(1.0, t.border)
            .child(
                text(
                    [
                        "Sessions",
                        "Tokens",
                        "Cost by model",
                        "Handoffs",
                        "Tools",
                        "Problems",
                    ][at % 6],
                )
                .font(size::HEADING)
                .color(t.text),
            )
            .child(bars)
            .child(
                text("Every bar is one day of the last weeks")
                    .font(size::SMALL)
                    .color(t.muted),
            )
    };
    let mut page = col()
        .w_full()
        .h_full()
        .pl(256.0)
        .pr(20.0)
        .pt(20.0)
        .gap(16.0);
    for line in 0..5 {
        page = page.child(
            row()
                .w_full()
                .gap(16.0)
                .child(card(line * 3))
                .child(card(line * 3 + 1))
                .child(card(line * 3 + 2)),
        );
    }
    page
}

fn tabs(t: &Theme, picked: usize) -> El {
    let mut strip = row().h(34.0).items_center();
    strip = strip.child(
        glass::surface(t, Level::Control, 15.0)
            .key("marker")
            .absolute(0.0, 2.0)
            .size(92.0, 30.0)
            .offset(picked as f32 * 92.0, 0.0)
            .offset_motion(motion::MORPH),
    );
    for (at, name) in ["Overview", "Models", "Tools"].into_iter().enumerate() {
        strip = strip.child(
            row()
                .key(name)
                .size(92.0, 34.0)
                .center()
                .on_press(move |app: &mut App| app.slot_mut::<Demo>().tab = at)
                .child(text(name).font(size::STRONG).color(if at == picked {
                    t.text
                } else {
                    t.text_2
                })),
        );
    }
    strip
}

fn menu(t: &Theme) -> El {
    let mut list = glass::surface(t, Level::Floating, 18.0)
        .key("menu")
        .absolute(860.0, 60.0)
        .w(300.0)
        .transition(motion::popover());
    let mut rows = col().w_full().padding(8.0);
    for (at, name) in [
        "Open session",
        "Compare with another",
        "Show the plan",
        "Copy a link",
    ]
    .into_iter()
    .enumerate()
    {
        rows = rows.child(
            row()
                .w_full()
                .h(38.0)
                .px(12.0)
                .items_center()
                .radius(10.0)
                .fill(t.text.alpha(if at == 1 { 0.08 } else { 0.0 }))
                .child(text(name).font(size::BODY).color(t.text))
                .child(el().grow(1.0))
                .child(
                    text(["Enter", "C", "P", "L"][at])
                        .font(size::SMALL)
                        .color(t.muted),
                ),
        );
    }
    list = list.child(rows);
    list
}

fn view(app: &App, cx: &mut Cx<App>) -> El {
    let t = Theme::of(app, cx);
    let demo = app.slot::<Demo>();
    let mut side = col().w_full().px(14.0).pt(64.0).gap(14.0);
    for (at, name) in ["Overview", "Work", "Trends", "Compare", "Doctor"]
        .into_iter()
        .enumerate()
    {
        side =
            side.child(
                text(name)
                    .font(size::BODY)
                    .color(if at == 0 { t.text } else { t.muted }),
            );
    }
    let toggle = widgets::icon_button(
        &t,
        "menu button",
        &icons::CLOSE,
        "Menu",
        |app: &mut App, _| {
            let d = app.slot_mut::<Demo>();
            d.menu = !d.menu;
        },
    );
    let blob =
        |x: f32, y: f32, s: f32, c: Color| el().absolute(x, y).size(s, s).radius(s / 2.0).fill(c);
    el().w_full()
        .h_full()
        .child(glass::backdrop(&t))
        .child(content(&t))
        .child(blob(60.0, 380.0, 150.0, t.chart[2]))
        .child(blob(140.0, 470.0, 150.0, t.chart[4]))
        .child(
            glass::surface(&t, Level::Bar, 0.0)
                .key("side")
                .absolute(0.0, 0.0)
                .w(240.0)
                .h_full()
                .child(side),
        )
        .child(
            glass::surface(&t, Level::Bar, 0.0)
                .key("top")
                .absolute(240.0, 0.0)
                .w_frac(1.0)
                .pr(260.0)
                .h(52.0)
                .child(
                    row()
                        .w_full()
                        .h_full()
                        .px(16.0)
                        .gap(14.0)
                        .items_center()
                        .child(tabs(&t, demo.map_or(0, |d| d.tab)))
                        .child(el().grow(1.0))
                        .child(toggle),
                ),
        )
        .children(demo.is_some_and(|d| d.menu).then(|| menu(&t)))
}
