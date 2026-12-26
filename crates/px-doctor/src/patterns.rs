//! Changes and outliers in the history, with the sessions behind each.

use px_ui::api::params;
use px_ui::route::{CompareTab, NewTask, ReplayProject};
use px_ui::theme::{digits, size};
use px_ui::widgets::{self, Look};
use px_ui::{App, Route, Theme, doctor, float, fmt, motion};
use rune::{El, Span, col, el, rich, row, text};
use serde::Deserialize;

use crate::{
    Filter, Reference, caption, fact, filters, go_context, go_session, link, source_label,
};

#[derive(Default)]
pub struct PatternsState {
    pub filter: Filter,
    pub category: usize,
    pub all: bool,
    pub open: Option<i64>,
    pub tab: usize,
}

fn state(app: &mut App) -> &mut PatternsState {
    app.slot_mut()
}

const CATEGORIES: [&str; 6] = [
    "All",
    "Activity",
    "Models",
    "Projects",
    "Efficiency",
    "Data quality",
];
/// (id for the API, label)
const EVIDENCE: [(&str, &str); 5] = [
    ("supporting", "Supporting"),
    ("eligible", "Eligible"),
    ("comparison", "Comparison"),
    ("examples", "Examples"),
    ("methodology", "Method"),
];
const SHOWN: usize = 8;

#[derive(Deserialize, Default)]
#[serde(default)]
struct Finding {
    id: i64,
    insight_type: String,
    category: String,
    title: String,
    summary: String,
    classification: String,
    scope: String,
    is_global: bool,
    scope_project_id: Option<i64>,
    scope_source: Option<String>,
    period_start: Option<String>,
    period_end: Option<String>,
    comparison_from: Option<String>,
    comparison_to: Option<String>,
    metric_value: Option<f64>,
    baseline_value: Option<f64>,
    sample_size: i64,
    eligible_population: i64,
    coverage: Option<f64>,
    evidence: Vec<Reference>,
    breakdown: Vec<Part>,
    composition_effect: bool,
    confidence_rationale: String,
    limitations: Vec<String>,
    verification_method: String,
    suggested_action: String,
    analysis_version: String,
    generated_at: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Part {
    label: String,
    current: Option<f64>,
    previous: Option<f64>,
    change_percent: Option<f64>,
    sample_size: i64,
    previous_sample_size: Option<i64>,
    note: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Sessions {
    total: i64,
    from: Option<String>,
    to: Option<String>,
    sessions: Vec<Session>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Session {
    id: String,
    title: Option<String>,
    project_name: Option<String>,
    started_at: Option<String>,
    source_name: String,
    tool_call_count: i64,
    estimated_cost_usd: f64,
    note: Option<String>,
}

impl Finding {
    /// A value in the unit of this finding.
    fn write(&self, v: f64) -> String {
        match &*self.insight_type {
            "errors_per_tool_call_change" => format!("{v:.2}%"),
            "token_concentration"
            | "expenditure_concentration"
            | "recurring_tool_errors"
            | "multi_model_session_growth"
            | "source_usage_share_change"
            | "incomplete_source_telemetry"
            | "model_usage_share_change" => format!("{v:.1}%"),
            "tokens_per_session_change" => fmt::compact(v),
            "tool_calls_per_session_change" => format!("{v:.1}"),
            "session_activity_change" => format!("{v:.2}"),
            _ if v.fract() == 0.0 => fmt::number(v),
            _ => format!("{v:.2}"),
        }
    }

    fn change(&self, part: &Part) -> String {
        let Some(v) = part.change_percent else {
            return "—".into();
        };
        let sign = if v > 0.0 {
            "+"
        } else if v < 0.0 {
            "−"
        } else {
            ""
        };
        // The difference of two shares is in points, not in percent.
        let points = [
            "source_usage_share_change",
            "model_usage_share_change",
            "multi_model_session_growth",
        ]
        .contains(&&*self.insight_type);
        format!("{sign}{:.1}{}", v.abs(), if points { " pp" } else { "%" })
    }

    fn numbers(&self) -> String {
        let mut parts = Vec::new();
        if let Some(v) = self.metric_value {
            parts.push(format!("Metric {}", self.write(v)));
        }
        match self.baseline_value {
            // A count next to the number of sessions it came from is a share.
            Some(v) if v == self.eligible_population as f64 => {
                parts.push(format!("out of {}", fmt::number(v)))
            }
            Some(v) => parts.push(format!("baseline {}", self.write(v))),
            None => {}
        }
        parts.push(format!(
            "{} sample · {} eligible",
            fmt::number(self.sample_size as f64),
            fmt::number(self.eligible_population as f64)
        ));
        if let Some(v) = self.coverage {
            parts.push(format!("coverage {}", fmt::percent(v)));
        }
        parts.join(" · ")
    }

    fn scope(&self) -> &'static str {
        match &*self.scope {
            _ if self.is_global => "Global",
            "project+source" => "Project + source",
            "project" => "Project",
            "source" => "Source",
            _ => "All indexed",
        }
    }

    fn project(&self) -> Option<i64> {
        self.scope_project_id
            .or_else(|| self.evidence.iter().find_map(|e| e.project_id))
    }
}

fn dates(from: &Option<String>, to: &Option<String>, none: &str) -> String {
    if from.is_none() && to.is_none() {
        return none.into();
    }
    format!(
        "{} → {}",
        from.as_deref().unwrap_or("…"),
        to.as_deref().unwrap_or("…")
    )
}

pub(crate) fn classification(word: &str) -> String {
    let words = word.replace('_', " ");
    let mut letters = words.chars();
    letters
        .next()
        .map_or(String::new(), |c| c.to_uppercase().chain(letters).collect())
}

pub fn view(t: &Theme, app: &App, page: &mut Vec<El>, layer: &mut Vec<El>) {
    let none = PatternsState::default();
    let s = app.slot::<PatternsState>().unwrap_or(&none);
    page.push(filters(
        t,
        app,
        &s.filter,
        |app| &mut state(app).filter,
        layer,
    ));
    page.push(
        row()
            .w_full()
            .flex_wrap()
            .gaps(6.0, 14.0)
            .center_y()
            .child(widgets::segmented(
                t,
                "category",
                &CATEGORIES,
                s.category,
                |app, i, _| {
                    let s = state(app);
                    (s.category, s.all) = (i, false);
                },
            ))
            .child(
                widgets::muted(
                    t,
                    "Changes and outliers in your history. They show what happened, not why.",
                )
                .wrap(),
            ),
    );

    let path = format!(
        "/api/insights?{}",
        s.filter
            .params(app, (s.category > 0).then(|| CATEGORIES[s.category]))
    );
    let answer = app.query::<Vec<Finding>>(&path);
    let list = match (&answer.data, &answer.error) {
        (Some(list), _) => list,
        (None, Some(error)) => return page.push(widgets::failed(t, error, path)),
        (None, None) => return page.extend((0..3).map(|_| widgets::card_loading(t, 118.0))),
    };
    if list.is_empty() {
        return page.push(widgets::card(t).child(widgets::empty(
            t,
            "No patterns found",
            "No deterministic insights match these filters for the selected period.",
            None,
        )));
    }
    let shown = if s.all {
        list.len()
    } else {
        list.len().min(SHOWN)
    };
    page.extend(list[..shown].iter().map(|f| {
        let id = f.id;
        let see = widgets::button(t, "see", "See the sessions", Look::Plain, move |app, _| {
            let s = state(app);
            (s.open, s.tab) = (Some(id), 0);
        });
        widgets::card(t)
            .key(format!("finding {id}"))
            .transition(motion::row())
            .child(
                row()
                    .w_full()
                    .center_y()
                    .gap(16.0)
                    .child(
                        col()
                            .grow(1.0)
                            .w(0.0)
                            .gap(6.0)
                            .child(caption(&f.category, t.muted))
                            .child(widgets::heading(t, f.title.clone()).wrap())
                            .child(widgets::body(t, doctor::plain_text(app, &f.summary))),
                    )
                    .child(see),
            )
    }));
    if list.len() > SHOWN {
        let label = if s.all {
            "Show fewer".into()
        } else {
            format!("Show all {}", list.len())
        };
        page.push(row().child(link(t, "all patterns", &label, |app, _| {
            let s = state(app);
            s.all = !s.all;
        })));
    }
    if let Some(f) = list.iter().find(|f| Some(f.id) == s.open) {
        layer.extend(float::drawer(
            t,
            "finding",
            &f.category,
            &f.title,
            Some(format!(
                "{} · {}",
                classification(&f.classification),
                f.scope()
            )),
            detail(t, app, f, s.tab),
            |app, _| state(app).open = None,
        ));
    }
}

fn detail(t: &Theme, app: &App, f: &Finding, tab: usize) -> Vec<El> {
    let mut out = vec![widgets::body(t, doctor::plain_text(app, &f.summary))];
    if f.composition_effect {
        out.push(row().child(widgets::pill("Possible composition effect", t.warn)));
    }
    out.push(workbench(
        t,
        f.project(),
        f.evidence.iter().find_map(|e| e.session_id.clone()),
    ));
    out.push(fact(t, "Supporting numbers", &f.numbers()));
    out.push(fact(
        t,
        "Time period",
        &dates(&f.period_start, &f.period_end, "All recorded dates"),
    ));
    out.push(fact(
        t,
        "Comparison period",
        &dates(&f.comparison_from, &f.comparison_to, "None"),
    ));
    out.push(fact(t, "Reliability", &f.confidence_rationale));
    out.push(fact(t, "Suggested next action", &f.suggested_action));
    if !f.breakdown.is_empty() {
        out.push(breakdown(t, f));
    }
    if !f.limitations.is_empty() {
        out.push(limitations(t, &f.limitations));
    }

    out.push(widgets::heading(t, "Evidence"));
    out.push(widgets::segmented(
        t,
        "evidence",
        &EVIDENCE.map(|e| e.1),
        tab,
        |app, i, _| state(app).tab = i,
    ));
    if tab == 4 {
        let coverage = f.coverage.map_or("—".into(), fmt::percent);
        out.push(fact(t, "Calculation methodology", &f.verification_method));
        out.push(fact(
            t,
            "Sample / eligible / coverage",
            &format!(
                "{} / {} / {coverage}",
                fmt::number(f.sample_size as f64),
                fmt::number(f.eligible_population as f64)
            ),
        ));
        out.push(fact(t, "Analysis version", &f.analysis_version));
        out.push(fact(t, "Generated at", &fmt::full_date(&f.generated_at)));
        out.push(widgets::muted(
            t,
            if f.evidence.is_empty() {
                "No direct evidence references."
            } else {
                "Evidence references"
            },
        ));
        out.extend(f.evidence.iter().enumerate().map(|(i, e)| {
            let place = e.clone();
            row().w_full().child(
                link(t, format!("reference {i}"), &e.label(app), move |app, _| {
                    place.open(app)
                })
                .shrink(),
            )
        }));
        return out;
    }
    let (from, to) = if tab == 2 {
        (&f.comparison_from, &f.comparison_to)
    } else {
        (&f.period_start, &f.period_end)
    };
    let path = format!(
        "/api/insights/{}/sessions?{}",
        f.id,
        params(&[
            ("kind", Some(EVIDENCE[tab].0.into())),
            ("limit", Some("50".into())),
            ("offset", Some("0".into())),
            ("from", from.clone()),
            ("to", to.clone()),
        ])
    );
    let answer = app.query::<Sessions>(&path);
    match (&answer.data, &answer.error) {
        (Some(a), _) => {
            out.push(
                widgets::muted(
                    t,
                    format!(
                        "{} · {} → {} · UTC calendar days",
                        fmt::count(a.total, "session"),
                        a.from.as_deref().unwrap_or("any date"),
                        a.to.as_deref().unwrap_or("any date")
                    ),
                )
                .wrap(),
            );
            if a.sessions.is_empty() {
                out.push(widgets::muted(
                    t,
                    "No sessions match this evidence view and date range.",
                ));
            }
            out.push(col().w_full().gap(2.0).children(a.sessions.iter().map(|x| {
                let title = x.title.clone().unwrap_or_else(|| x.id.clone());
                let about = [
                    x.project_name.clone().unwrap_or("No project".into()),
                    x.started_at.as_deref().map_or("—".into(), fmt::short_date),
                    source_label(app, &x.source_name),
                    fmt::count(x.tool_call_count, "tool call"),
                    fmt::usd(x.estimated_cost_usd),
                ]
                .join(" · ");
                session(t, &x.id, &title, &about, x.note.as_deref())
            })));
        }
        (None, Some(error)) => out.push(widgets::failed(t, error, path)),
        (None, None) => out.extend([
            widgets::muted(t, "Loading sessions…"),
            widgets::skeleton(t, 420.0, 160.0),
        ]),
    }
    out
}

pub(crate) fn session(t: &Theme, id: &str, title: &str, about: &str, note: Option<&str>) -> El {
    let place = id.to_string();
    let mut line = col()
        .key(format!("session {id}"))
        .role("button")
        .label(title)
        .focusable(true)
        .w_full()
        .px(8.0)
        .py(8.0)
        .gap(3.0)
        .radius(9.0)
        .hover(t.text.alpha(0.06))
        .on_press(move |app: &mut App, _: &mut rune::Tx| go_session(app, &place, None))
        .child(
            text(title.to_string())
                .font(size::BODY)
                .color(t.text)
                .truncate(),
        )
        .child(caption(about, t.muted).wrap());
    if let Some(note) = note.filter(|n| !n.is_empty()) {
        line = line.child(caption(note, t.text_2).wrap());
    }
    line
}

pub(crate) fn limitations(t: &Theme, list: &[String]) -> El {
    col()
        .w_full()
        .gap(6.0)
        .child(widgets::muted(t, "Limitations"))
        .children(list.iter().map(|l| {
            rich(format!("•  {l}"), Vec::<Span>::new())
                .font(size::BODY)
                .color(t.text_2)
                .wrap()
                .w_full()
        }))
}

/// What can be made from a finding.
pub(crate) fn workbench(t: &Theme, project: Option<i64>, session: Option<String>) -> El {
    let mut out = row().w_full().flex_wrap().gaps(8.0, 8.0);
    if project.is_some() {
        out = out.child(widgets::button(
            t,
            "context",
            "Generate context",
            Look::Plain,
            move |app, _| go_context(app, project),
        ));
    }
    if let Some(id) = session {
        out = out.child(widgets::button(
            t,
            "task",
            "Make a task",
            Look::Plain,
            move |app, _| {
                app.slot_mut::<NewTask>().0 = Some(id.clone());
                app.go(Route::Compare(CompareTab::Sets));
            },
        ));
    }
    if project.is_some() {
        out = out.child(widgets::button(
            t,
            "replay",
            "Inspect environment",
            Look::Plain,
            move |app, _| {
                app.slot_mut::<ReplayProject>().0 = project;
                app.go(Route::Compare(CompareTab::Replay));
            },
        ));
    }
    out
}

fn breakdown(t: &Theme, f: &Finding) -> El {
    let cell = |w: f32, s: String| {
        row()
            .w(w)
            .justify_end()
            .child(text(s).font(digits(size::SMALL)).color(t.text))
    };
    let line = |name: El, cells: [String; 4]| {
        let [a, b, c, d] = cells;
        row()
            .w_full()
            .gap(8.0)
            .center_y()
            .child(name.grow(1.0).w(0.0))
            .child(cell(64.0, a))
            .child(cell(64.0, b))
            .child(cell(72.0, c))
            .child(cell(64.0, d))
    };
    let value = |v: Option<f64>| v.map_or("—".into(), |v| f.write(v));
    let head = line(
        widgets::muted(t, "Group"),
        ["Current", "Previous", "Change", "Sample"].map(String::from),
    )
    .opacity(0.7);
    el().w_full().child(
        col()
            .w_full()
            .gap(9.0)
            .child(head)
            .children(f.breakdown.iter().map(|p| {
                let sample = p
                    .previous_sample_size
                    .map_or(String::new(), |n| format!(" / {}", fmt::number(n as f64)));
                let mut name = col().gap(2.0).child(
                    text(p.label.clone())
                        .font(size::SMALL)
                        .color(t.text)
                        .truncate(),
                );
                if let Some(note) = p.note.as_deref().filter(|n| !n.is_empty()) {
                    name = name.child(caption(note, t.muted).wrap());
                }
                line(
                    name,
                    [
                        value(p.current),
                        value(p.previous),
                        f.change(p),
                        format!("{}{sample}", fmt::number(p.sample_size as f64)),
                    ],
                )
            })),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_have_the_unit_of_the_finding() {
        let f = Finding {
            insight_type: "model_usage_share_change".into(),
            metric_value: Some(42.0),
            baseline_value: Some(30.5),
            sample_size: 1200,
            eligible_population: 40,
            coverage: Some(0.5),
            ..Default::default()
        };
        assert_eq!(
            f.numbers(),
            "Metric 42.0% · baseline 30.5% · 1,200 sample · 40 eligible · coverage 50%"
        );
        assert_eq!(
            f.change(&Part {
                change_percent: Some(-3.25),
                ..Default::default()
            }),
            "−3.2 pp"
        );
        let count = Finding {
            metric_value: Some(4.0),
            baseline_value: Some(40.0),
            eligible_population: 40,
            ..Default::default()
        };
        assert_eq!(
            count.numbers(),
            "Metric 4 · out of 40 · 0 sample · 40 eligible"
        );
    }
}
