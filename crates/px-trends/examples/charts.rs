//! The shared charts with made-up data, to look at them and to time them:
//! `cargo run -p px-trends --example charts -- --snap out.png --scene dense`
use px_ui::chart::{Data, Series, Style, Usage, sparkline, usage};
use px_ui::widgets::{self, Screen};
use px_ui::{App, Theme, fmt};
use rune::Cx;
use std::rc::Rc;

#[derive(Default)]
struct Demo {
    dense: bool,
    lines: bool,
    other: bool,
}

fn data(t: &Theme, columns: usize, series: usize, other: bool) -> Data {
    let agents = [
        "claude_code",
        "gemini_cli",
        "opencode",
        "antigravity",
        "codex_cli",
        "cursor",
        "pi",
        "hermes",
        "copilot_cli",
        "deepseek_dsh",
        "mistral_vibe",
    ];
    let value = |s: usize, i: usize| {
        let wave = ((i * (s + 3) + s * 7) as f32 * if other { 0.31 } else { 0.23 })
            .sin()
            .max(0.0);
        if (i + s).is_multiple_of(7) {
            0.0
        } else {
            wave * 0.3 / (s + 1) as f32
        }
    };
    Data {
        labels: (0..columns).map(|i| format!("Week of Nov {i}")).collect(),
        series: (0..series)
            .map(|s| Series {
                name: agents[s].into(),
                color: t.agent(agents[s]),
                values: (0..columns).map(|i| value(s, i)).collect(),
            })
            .collect(),
        format: Rc::new(|v| fmt::usd(f64::from(v))),
    }
}

fn view(app: &App, cx: &mut Cx<App>) -> Screen {
    let t = Theme::of(app, cx);
    let none = Demo::default();
    let demo = app.slot::<Demo>().unwrap_or(&none);
    let d = if demo.dense {
        data(&t, 400, 11, demo.other)
    } else {
        data(&t, 17, 6, demo.other)
    };
    let style = if demo.lines {
        Style::Lines
    } else {
        Style::Bars
    };
    let small = data(&t, 5, 1, demo.other);
    widgets::page(
        &t,
        "charts",
        [
            widgets::card(&t).child(usage(&t, "main", &d, style, 340.0)),
            widgets::card(&t).child(
                Usage::new("strip", &small)
                    .peak()
                    .height(64.0)
                    .without_labels()
                    .build(&t),
            ),
            widgets::card(&t).child(sparkline(
                &t,
                "spark",
                &[0.0, 0.0, 1.0, 3.0, 2.0, 9.0],
                t.agent("claude_code"),
                300.0,
                34.0,
            )),
            widgets::button(&t, "swap", "Change", widgets::Look::Plain, |app, _| {
                let d = app.slot_mut::<Demo>();
                d.other = !d.other;
            }),
            widgets::button(&t, "style", "Style", widgets::Look::Plain, |app, _| {
                let d = app.slot_mut::<Demo>();
                d.lines = !d.lines;
            }),
        ],
    )
    .into()
}

fn main() {
    px_ui::preview::run(
        view,
        &[
            ("lines", |app| app.slot_mut::<Demo>().lines = true),
            ("dense", |app| app.slot_mut::<Demo>().dense = true),
            ("dense-lines", |app| {
                let d = app.slot_mut::<Demo>();
                d.dense = true;
                d.lines = true;
            }),
        ],
    );
}
