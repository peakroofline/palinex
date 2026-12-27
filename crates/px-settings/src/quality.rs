//! What the logs do not contain. Loaded only when the user opens it.

use px_ui::theme::{digits, size};
use px_ui::widgets::{self, Look};
use px_ui::{App, Theme, fmt};
use rune::{El, col, el, row, text};
use serde::Deserialize;
use serde_json::json;

use crate::{SettingsState, link, note, small, state};

const PATH: &str = "/api/data-quality";

#[derive(Deserialize, Default)]
#[serde(default)]
struct Quality {
    indexed_sessions: i64,
    associated_sessions: i64,
    unassociated_sessions: i64,
    missing_timestamps: i64,
    unknown_models: i64,
    sessions_missing_token_usage: i64,
    sessions_without_model_usage: i64,
    sessions_zero_token_with_model: i64,
    sessions_missing_tool_telemetry: i64,
    parsing_failures: i64,
    earliest_activity: Option<String>,
    latest_activity: Option<String>,
    last_completed_scan: Option<String>,
    sources: Vec<Source>,
    issues: Vec<Issue>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Source {
    display_name: String,
    sessions: i64,
    unassociated_sessions: i64,
    missing_timestamps: i64,
    unknown_models: i64,
    sessions_missing_token_usage: i64,
    sessions_missing_tool_telemetry: i64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Issue {
    source_name: Option<String>,
    message: String,
    created_at: String,
}

pub fn view(t: &Theme, app: &App, s: &SettingsState) -> El {
    let toggle = link(
        t,
        "quality".into(),
        if s.quality { "Hide" } else { "Show" },
        |app, _| {
            let s = state(app);
            s.quality = !s.quality;
        },
    );
    let card = widgets::section(t, "Data quality", Some(toggle))
        .child(note(t, "What the logs do not contain."));
    if !s.quality {
        return card;
    }
    let answer = app.query::<Quality>(PATH);
    let q = match (&answer.data, &answer.error) {
        (Some(q), _) => q,
        (None, Some(e)) => return card.child(widgets::failed(t, e, PATH)),
        (None, None) => return card.child(widgets::skeleton(t, 620.0, 300.0)),
    };
    let day = |d: &Option<String>| d.as_deref().map_or("—".into(), fmt::day);
    let n = |n: i64| fmt::number(n as f64);
    let facts = [
        ("Indexed sessions", n(q.indexed_sessions)),
        ("Associated sessions", n(q.associated_sessions)),
        ("Unassociated sessions", n(q.unassociated_sessions)),
        ("Missing timestamps", n(q.missing_timestamps)),
        ("Unknown models", n(q.unknown_models)),
        ("Zero recorded tokens", n(q.sessions_missing_token_usage)),
        ("No model usage rows", n(q.sessions_without_model_usage)),
        (
            "Zero tokens with known model",
            n(q.sessions_zero_token_with_model),
        ),
        ("No tool telemetry", n(q.sessions_missing_tool_telemetry)),
        ("Parsing failures", n(q.parsing_failures)),
        ("Earliest activity", day(&q.earliest_activity)),
        ("Latest activity", day(&q.latest_activity)),
        (
            "Last completed scan",
            q.last_completed_scan
                .as_deref()
                .map_or("—".into(), fmt::ago),
        ),
    ];
    let mut card = card.child(el().w_full().auto_fit_columns(170.0).gaps(14.0, 14.0).children(facts.map(|(name, value)| {
        col().gap(2.0).child(text(name).font(size::CAPTION).color(t.muted)).child(text(value).font(digits(size::STRONG)).color(t.text))
    }))).child(note(t, "Zero recorded tokens combines missing telemetry and genuine zero usage. Zero tokens with a known model identifies sessions where a model row exists but token counts are zero. No tool telemetry means no recorded tool calls; it does not prove tools were unused."));
    let line = |name: El, cells: [String; 6]| {
        cells.into_iter().fold(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(name.grow(1.0).w(0.0)),
            |line, c| {
                line.child(
                    row()
                        .w(78.0)
                        .justify_end()
                        .child(text(c).font(digits(size::SMALL)).color(t.text_2)),
                )
            },
        )
    };
    card = card
        .child(
            line(
                small(t, "Source"),
                [
                    "Sessions",
                    "No project",
                    "No time",
                    "No model",
                    "No tokens",
                    "No tools",
                ]
                .map(String::from),
            )
            .opacity(0.7),
        )
        .children(q.sources.iter().map(|x| {
            line(
                widgets::body(t, x.display_name.clone()).truncate(),
                [
                    x.sessions,
                    x.unassociated_sessions,
                    x.missing_timestamps,
                    x.unknown_models,
                    x.sessions_missing_token_usage,
                    x.sessions_missing_tool_telemetry,
                ]
                .map(n),
            )
        }));
    if !q.issues.is_empty() {
        card = card
            .child(widgets::strong(t, "Recent parsing issues"))
            .children(q.issues.iter().take(20).map(|i| {
                note(
                    t,
                    format!(
                        "{} · {} · {}",
                        i.source_name.as_deref().unwrap_or("scan"),
                        i.message,
                        fmt::ago(&i.created_at)
                    ),
                )
            }));
    }
    card.child(
        row().child(
            widgets::button(
                t,
                "relink",
                if s.relinking {
                    "Re-evaluating…"
                } else {
                    "Re-evaluate project links"
                },
                Look::Plain,
                |app, _| relink(app),
            )
            .disabled(s.relinking),
        ),
    )
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Linked {
    scanned_sessions: i64,
    explicit: i64,
    inferred: i64,
    unresolved: i64,
    changed: i64,
}

fn relink(app: &mut App) {
    state(app).relinking = true;
    app.api
        .post::<Linked>("/api/projects/recompute", &json!({}), |app, tx, answer| {
            state(app).relinking = false;
            match answer {
                Ok(r) => {
                    app.api.refresh("");
                    app.toast(
                        format!(
                            "Re-evaluated {}: {} explicit, {} inferred, {} unresolved, {} changed.",
                            fmt::count(r.scanned_sessions, "session"),
                            r.explicit,
                            r.inferred,
                            r.unresolved,
                            r.changed
                        ),
                        false,
                        tx,
                    );
                }
                Err(e) => app.toast(
                    format!("Project link re-evaluation failed: {}", e.message),
                    true,
                    tx,
                ),
            }
        });
}
