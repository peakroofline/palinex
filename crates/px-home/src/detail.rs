//! The panel that explains one figure of Home.

use px_ui::route::WorkFilter;
use px_ui::theme::{digits, size};
use px_ui::widgets;
use px_ui::{App, Route, Theme, api, float, fmt, models};
use rune::{Color, El, Tx, col, row, text};

use crate::HomeState;
use crate::data::{Model, Overview, Session, Status, Tool, plain_title};
use crate::parts::{action, bar, caption, dot, figures, link, push};
use crate::usage::share;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Detail {
    Sessions,
    Tokens,
    Cost,
    ToolCalls,
    ToolErrors,
    Kind(Tokens),
    Pricing,
    Unpriced,
    Model(String),
    Tool(String),
}

/// One kind of tokens.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tokens {
    Input,
    Output,
    CacheReads,
    CacheWrites,
}

impl Tokens {
    fn label(self) -> &'static str {
        match self {
            Tokens::Input => "Input tokens",
            Tokens::Output => "Output tokens",
            Tokens::CacheReads => "Cache reads",
            Tokens::CacheWrites => "Cache writes",
        }
    }

    fn note(self) -> &'static str {
        match self {
            Tokens::Input => "Recorded input tokens from model usage rows for the selected period.",
            Tokens::Output => {
                "Recorded output tokens from model usage rows for the selected period."
            }
            Tokens::CacheReads => {
                "Prompt-cache reads, recorded separately from input and output tokens and priced at the cache-read rate."
            }
            Tokens::CacheWrites => {
                "Prompt-cache writes, recorded separately from input and output tokens and priced at the cache-write rate."
            }
        }
    }

    fn of(self, m: &Model) -> f64 {
        match self {
            Tokens::Input => m.input_tokens,
            Tokens::Output => m.output_tokens,
            Tokens::CacheReads => m.cache_read_tokens,
            Tokens::CacheWrites => m.cache_write_tokens,
        }
    }

    fn total(self, o: &Overview) -> f64 {
        match self {
            Tokens::Input => o.total_input_tokens,
            Tokens::Output => o.total_output_tokens,
            Tokens::CacheReads => o.total_cache_read_tokens,
            Tokens::CacheWrites => o.total_cache_write_tokens,
        }
    }
}

impl Detail {
    fn title(&self) -> &str {
        match self {
            Detail::Sessions => "Sessions in scope",
            Detail::Tokens => "Tokens (in + out)",
            Detail::Cost => "Est. API-equiv cost",
            Detail::ToolCalls => "Tool calls",
            Detail::ToolErrors => "Tool errors",
            Detail::Kind(kind) => kind.label(),
            Detail::Pricing => "Pricing model",
            Detail::Unpriced => "Unknown-model tokens",
            Detail::Model(name) | Detail::Tool(name) => name,
        }
    }

    fn eyebrow(&self) -> &'static str {
        match self {
            Detail::Sessions | Detail::Tokens | Detail::Cost => "Home",
            Detail::ToolCalls | Detail::ToolErrors => "Activity signals",
            Detail::Kind(_) | Detail::Pricing | Detail::Unpriced => "Usage accounting",
            Detail::Model(_) => "Model",
            Detail::Tool(_) => "Tool",
        }
    }
}

pub fn open(app: &mut App, detail: Detail) {
    app.slot_mut::<HomeState>().detail = Some(detail);
}

fn go(app: &mut App, route: Route) {
    app.slot_mut::<HomeState>().detail = None;
    app.go(route);
}

fn to(t: &Theme, label: &str, main: bool, detail: Detail) -> El {
    action(t, label, main, move |app, _| open(app, detail.clone()))
}

fn page(t: &Theme, label: &str, main: bool, route: Route) -> El {
    action(t, label, main, move |app, _| go(app, route.clone()))
}

fn all_sessions(app: &mut App, from: Option<String>, to: Option<String>) {
    app.slot_mut::<HomeState>().detail = None;
    app.go_work(WorkFilter {
        from,
        to,
        ..WorkFilter::default()
    });
}

fn actions(buttons: impl IntoIterator<Item = El>) -> El {
    row().w_full().flex_wrap().gaps(8.0, 8.0).children(buttons)
}

fn note(t: &Theme, s: &str) -> El {
    widgets::muted(t, s).wrap()
}

fn head(t: &Theme, name: &str, side: El) -> El {
    row()
        .w_full()
        .center_y()
        .child(widgets::strong(t, name))
        .child(push())
        .child(side)
}

/// One line: a name with a bar and a note, and a value with a note.
struct Item<'a> {
    name: &'a str,
    bar: Option<(f64, Color)>,
    below: String,
    value: String,
    side: String,
}

#[allow(clippy::type_complexity)]
fn item(t: &Theme, i: Item, press: Option<Box<dyn Fn(&mut App)>>) -> El {
    let mut main = col()
        .grow(1.0)
        .w(0.0)
        .gap(5.0)
        .child(text(i.name).font(size::BODY).color(t.text).truncate());
    if let Some((part, color)) = i.bar {
        main = main.child(bar(t, part, color));
    }
    if !i.below.is_empty() {
        main = main.child(caption(t, &i.below).truncate());
    }
    let mut value = col()
        .items_end()
        .gap(4.0)
        .child(text(i.value).font(digits(size::BODY)).color(t.text));
    if !i.side.is_empty() {
        value = value.child(caption(t, &i.side));
    }
    let line = row()
        .w_full()
        .px(8.0)
        .py(8.0)
        .gap(14.0)
        .center_y()
        .radius(9.0)
        .child(main)
        .child(value);
    match press {
        Some(press) => line
            .key(format!("item {}", i.name))
            .role("button")
            .label(i.name)
            .focusable(true)
            .hover(t.text.alpha(0.06))
            .on_press(move |app: &mut App, _: &mut Tx| press(app)),
        None => line,
    }
}

fn list(items: Vec<El>) -> El {
    col().w_full().gap(2.0).children(items)
}

fn model_items(
    t: &Theme,
    o: &Overview,
    value: impl Fn(&Model) -> f64,
    write: impl Fn(&Model, f64, f64) -> (String, String, String),
) -> El {
    let mut rows: Vec<(&Model, f64)> = o.top_models.iter().map(|m| (m, value(m))).collect();
    rows.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.model.cmp(&b.0.model)));
    let (total, peak) = (
        rows.iter().map(|r| r.1).sum::<f64>(),
        rows.first().map_or(0.0, |r| r.1),
    );
    list(
        rows.into_iter()
            .map(|(m, v)| {
                let (below, value, side) = write(m, v, total);
                let (name, part) = (
                    m.model.clone(),
                    if peak > 0.0 {
                        (v / peak).max(0.02)
                    } else {
                        0.0
                    },
                );
                item(
                    t,
                    Item {
                        name: &m.model,
                        bar: Some((part, models::color(t.dark, &m.model))),
                        below,
                        value,
                        side,
                    },
                    Some(Box::new(move |app| open(app, Detail::Model(name.clone())))),
                )
            })
            .collect(),
    )
}

fn tool_items(t: &Theme, o: &Overview, errors: bool) -> El {
    let value = |x: &Tool| if errors { x.errors } else { x.calls };
    let mut rows: Vec<&Tool> = o.top_tools.iter().collect();
    rows.sort_by(|a, b| {
        value(b)
            .total_cmp(&value(a))
            .then(b.calls.total_cmp(&a.calls))
    });
    let peak = rows.first().map_or(0.0, |x| value(x));
    list(
        rows.into_iter()
            .map(|x| {
                let (other, word) = if errors {
                    (x.calls, "calls")
                } else {
                    (x.errors, "errors")
                };
                let (name, part) = (
                    x.tool_name.clone(),
                    if peak > 0.0 {
                        (value(x) / peak).max(0.02)
                    } else {
                        0.0
                    },
                );
                item(
                    t,
                    Item {
                        name: &x.tool_name,
                        bar: Some((part, if errors { t.bad } else { t.accent })),
                        value: fmt::number(value(x)),
                        side: if errors { "errors" } else { "calls" }.into(),
                        below: format!(
                            "{} {word} · {:.1}% error rate",
                            fmt::number(other),
                            x.error_rate()
                        ),
                    },
                    Some(Box::new(move |app| open(app, Detail::Tool(name.clone())))),
                )
            })
            .collect(),
    )
}

fn sessions(
    t: &Theme,
    app: &App,
    o: &Overview,
    status: Option<&Status>,
    title: &str,
    errors: bool,
) -> Vec<El> {
    let path = format!(
        "/api/sessions?{}",
        api::params(&[
            ("limit", Some("10".into())),
            ("offset", Some("0".into())),
            ("from", o.range_from.clone()),
            ("to", o.range_to.clone()),
            ("sort", Some(if errors { "errors" } else { "cost" }.into())),
        ])
    );
    let answer = app.query::<Vec<Session>>(&path);
    if let (None, Some(error)) = (&answer.data, &answer.error) {
        return vec![widgets::failed(t, error, path)];
    }
    let Some(rows) = answer.data else {
        return vec![
            note(t, "Loading sessions…"),
            widgets::skeleton(t, 420.0, 180.0),
        ];
    };
    if rows.is_empty() {
        return Vec::new();
    }
    let (from, to) = (o.range_from.clone(), o.range_to.clone());
    let all = link(t, "all sessions", "Open all sessions", move |app, _| {
        all_sessions(app, from.clone(), to.clone())
    });
    let items = rows
        .iter()
        .map(|s| {
            let (id, name) = (
                s.id.clone(),
                plain_title(s.title.as_deref().unwrap_or(&s.id)),
            );
            let when = s
                .started_at
                .as_deref()
                .map_or("no timestamp".into(), fmt::ago);
            let project = s.project_name.as_deref().unwrap_or("No project");
            let (value, side) = if errors {
                (
                    fmt::count(s.error_signals, "error"),
                    fmt::count(s.correction_signals, "signal"),
                )
            } else {
                (
                    fmt::usd(s.estimated_cost_usd),
                    format!("{} tok", fmt::compact(s.input_tokens + s.output_tokens)),
                )
            };
            let agent = status.map_or(s.source_name.as_str(), |x| x.label(&s.source_name));
            item(
                t,
                Item {
                    name: &name,
                    bar: None,
                    below: format!("{agent} · {project} · {when}"),
                    value,
                    side,
                },
                Some(Box::new(move |app| go(app, Route::Session(id.clone())))),
            )
            .key(format!("session {}", s.id))
        })
        .collect();
    vec![head(t, title, all), list(items)]
}

pub fn drawer(
    t: &Theme,
    app: &App,
    o: &Overview,
    status: Option<&Status>,
    detail: &Detail,
    scope: String,
) -> Vec<El> {
    float::drawer(
        t,
        "home detail",
        detail.eyebrow(),
        detail.title(),
        Some(scope),
        body(t, app, o, status, detail),
        |app, _| {
            app.slot_mut::<HomeState>().detail = None;
        },
    )
}

fn body(t: &Theme, app: &App, o: &Overview, status: Option<&Status>, detail: &Detail) -> Vec<El> {
    let each = |n: f64| {
        if o.total_sessions > 0 {
            n / o.total_sessions as f64
        } else {
            0.0
        }
    };
    let started = |n: i64| {
        format!(
            "{} of sessions started",
            share(n as f64, o.total_sessions as f64)
        )
    };
    let models = || caption(t, &fmt::count(o.total_models, "model"));
    let (from, until) = (o.range_from.clone(), o.range_to.clone());
    let every = move |label: &str, main| {
        let (from, until) = (from.clone(), until.clone());
        action(t, label, main, move |app, _| {
            all_sessions(app, from.clone(), until.clone())
        })
    };
    match detail {
        Detail::Sessions => {
            let mut out = vec![figures(
                t,
                vec![
                    (
                        "Sessions started",
                        fmt::number(o.total_sessions as f64),
                        format!("{} in scope", fmt::count(o.total_projects, "project")),
                    ),
                    (
                        "Sessions with recorded tokens",
                        fmt::percent(o.token_telemetry_coverage),
                        format!(
                            "{} without model usage rows",
                            o.sessions_without_model_usage
                        ),
                    ),
                    (
                        "Zero-token sessions",
                        fmt::number(o.sessions_zero_token as f64),
                        started(o.sessions_zero_token),
                    ),
                    (
                        "Avg tokens per session",
                        if o.total_sessions > 0 {
                            fmt::compact(each(o.all_tokens()).round())
                        } else {
                            "—".into()
                        },
                        "Recorded usage in period / sessions started".into(),
                    ),
                ],
            )];
            out.extend(sessions(
                t,
                app,
                o,
                status,
                "Sessions by cost (top 10)",
                false,
            ));
            out.push(actions([every("Open sessions", true)]));
            out
        }
        Detail::Tokens => vec![
            figures(
                t,
                [
                    Tokens::Input,
                    Tokens::Output,
                    Tokens::CacheReads,
                    Tokens::CacheWrites,
                ]
                .map(|k| {
                    let note = match k {
                        Tokens::Input | Tokens::Output => {
                            format!("{} of billable tokens", share(k.total(o), o.all_tokens()))
                        }
                        _ => "Recorded separately from input and output".into(),
                    };
                    (k.label(), fmt::compact(k.total(o)), note)
                })
                .into(),
            ),
            note(
                t,
                "Tokens (in + out) adds input and output tokens. Cache reads and writes are counted separately.",
            ),
            head(t, "Tokens (in + out) by model", models()),
            model_items(t, o, Model::in_out, |m, v, total| {
                (
                    format!(
                        "{} · {} in · {} out",
                        fmt::count(m.sessions, "session"),
                        fmt::compact(m.input_tokens),
                        fmt::compact(m.output_tokens)
                    ),
                    fmt::compact(v),
                    share(v, total),
                )
            }),
            actions([
                page(t, "Open Trends", true, Route::Trends),
                to(t, "Cost breakdown", false, Detail::Cost),
            ]),
        ],
        Detail::Cost => {
            let mut buttons = vec![to(t, "Pricing model", true, Detail::Pricing)];
            if o.unknown_model_tokens > 0.0 {
                buttons.push(to(t, "Unpriced models", false, Detail::Unpriced));
            }
            buttons.push(page(t, "Open Trends", false, Route::Trends));
            vec![
                figures(
                    t,
                    vec![
                        (
                            "Est. API-equiv cost",
                            fmt::usd(o.estimated_cost_usd),
                            "Modeled list-price estimate, not actual billing".into(),
                        ),
                        (
                            "Tokens with a list price",
                            fmt::percent(o.token_pricing_coverage),
                            format!("{} · {}", o.pricing_source, o.pricing_version),
                        ),
                        (
                            "Unpriced tokens",
                            fmt::compact(o.unknown_model_tokens),
                            "On unknown/placeholder models".into(),
                        ),
                        (
                            "Avg cost per session",
                            if o.total_sessions > 0 {
                                fmt::usd(each(o.estimated_cost_usd))
                            } else {
                                "—".into()
                            },
                            "In period".into(),
                        ),
                    ],
                ),
                head(t, "Cost by model", models()),
                model_items(
                    t,
                    o,
                    |m| m.estimated_cost_usd,
                    |m, v, total| {
                        (
                            format!(
                                "{} · {} tok",
                                fmt::count(m.sessions, "session"),
                                fmt::compact(m.in_out())
                            ),
                            fmt::usd(v),
                            format!("{} of cost", share(v, total)),
                        )
                    },
                ),
                actions(buttons),
            ]
        }
        Detail::Kind(kind) => {
            let (total, billable) = (kind.total(o), o.all_tokens());
            let with = o.top_models.iter().filter(|m| kind.of(m) > 0.0).count();
            vec![
                figures(
                    t,
                    vec![
                        (
                            kind.label(),
                            fmt::compact(total),
                            format!("{} tokens", fmt::number(total)),
                        ),
                        (
                            "Share of billable tokens",
                            share(total, billable),
                            format!("{} billable tokens total", fmt::compact(billable)),
                        ),
                        (
                            "Models with recorded tokens",
                            with.to_string(),
                            format!(
                                "of {} in scope",
                                fmt::count(o.top_models.len() as i64, "model")
                            ),
                        ),
                    ],
                ),
                note(t, kind.note()),
                head(
                    t,
                    &format!("{} by model", kind.label()),
                    caption(t, "Select a model for full details"),
                ),
                model_items(
                    t,
                    o,
                    |m| kind.of(m),
                    |m, v, _| {
                        (
                            format!(
                                "{} · {} turns",
                                fmt::count(m.sessions, "session"),
                                fmt::number(m.turns as f64)
                            ),
                            fmt::compact(v),
                            format!("{} of total", share(v, total)),
                        )
                    },
                ),
                actions([
                    to(t, "All token usage", true, Detail::Tokens),
                    to(t, "Cost breakdown", false, Detail::Cost),
                    page(t, "Open Trends", false, Route::Trends),
                ]),
            ]
        }
        Detail::ToolCalls => {
            let top = o.top_tools.first();
            vec![
                figures(
                    t,
                    vec![
                        (
                            "Tool calls",
                            fmt::number(o.total_tool_calls),
                            if o.total_sessions > 0 {
                                format!("{:.1} per session started", each(o.total_tool_calls))
                            } else {
                                "No sessions in scope".into()
                            },
                        ),
                        (
                            "Tools in table",
                            o.top_tools.len().to_string(),
                            "Distinct tool names recorded in period".into(),
                        ),
                        (
                            "Tool errors",
                            fmt::number(o.total_errors),
                            format!("{} of calls", share(o.total_errors, o.total_tool_calls)),
                        ),
                        (
                            "Top tool",
                            top.map_or("—".into(), |x| x.tool_name.clone()),
                            top.map_or("No tool calls".into(), |x| {
                                format!("{} calls", fmt::number(x.calls))
                            }),
                        ),
                    ],
                ),
                head(t, "Calls by tool", caption(t, "Select a tool for details")),
                tool_items(t, o, false),
                actions([
                    page(t, "Open Trends", true, Route::Trends),
                    to(t, "Tool errors", false, Detail::ToolErrors),
                ]),
            ]
        }
        Detail::ToolErrors => {
            let top = o
                .top_tools
                .iter()
                .max_by(|a, b| a.errors.total_cmp(&b.errors))
                .filter(|x| x.errors > 0.0);
            let mut out = vec![
                figures(
                    t,
                    vec![
                        (
                            "Tool errors",
                            fmt::number(o.total_errors),
                            if o.total_tool_calls > 0.0 {
                                format!("{:.2} per tool call", o.total_errors / o.total_tool_calls)
                            } else {
                                "No tool calls".into()
                            },
                        ),
                        (
                            "Error rate",
                            share(o.total_errors, o.total_tool_calls),
                            "Errors / recorded tool calls".into(),
                        ),
                        (
                            "Tools with errors",
                            o.top_tools
                                .iter()
                                .filter(|x| x.errors > 0.0)
                                .count()
                                .to_string(),
                            "Distinct tool names".into(),
                        ),
                        (
                            "Top error tool",
                            top.map_or("—".into(), |x| x.tool_name.clone()),
                            top.map_or("No errors".into(), |x| {
                                fmt::count(x.errors as i64, "error")
                            }),
                        ),
                    ],
                ),
                head(t, "Errors by tool", caption(t, "Select a tool for details")),
                tool_items(t, o, true),
            ];
            out.extend(sessions(
                t,
                app,
                o,
                status,
                "Sessions by error signals",
                true,
            ));
            out.push(actions([
                every("Open sessions", true),
                to(t, "All tool calls", false, Detail::ToolCalls),
            ]));
            out
        }
        Detail::Pricing => {
            let named = |s: &str| {
                if s.is_empty() {
                    "unknown".to_string()
                } else {
                    s.into()
                }
            };
            let mut buttons = Vec::new();
            if o.unknown_model_tokens > 0.0 {
                buttons.push(to(t, "Unpriced models", true, Detail::Unpriced));
            }
            buttons.push(page(t, "Open settings", false, Route::Settings));
            vec![
                figures(
                    t,
                    vec![
                        (
                            "Pricing source",
                            named(&o.pricing_source),
                            "Local static list prices".into(),
                        ),
                        (
                            "Pricing version",
                            named(&o.pricing_version),
                            "A new version prices the models again on rescan".into(),
                        ),
                        (
                            "Tokens with a list price",
                            fmt::percent(o.token_pricing_coverage),
                            "Share of recorded tokens".into(),
                        ),
                        (
                            "Unpriced tokens",
                            fmt::compact(o.unknown_model_tokens),
                            "On unknown/placeholder models".into(),
                        ),
                    ],
                ),
                note(
                    t,
                    "Cost is a modeled list-price estimate for the selected period, not actual provider billing. Tokens on unknown or placeholder models have no list price and are excluded from cost. A rescan refreshes stale model pricing.",
                ),
                head(
                    t,
                    "Model pricing status",
                    caption(t, "Select a model for details"),
                ),
                model_items(
                    t,
                    o,
                    |m| m.estimated_cost_usd,
                    |m, v, _| {
                        (
                            format!(
                                "{} · {} tokens (in + out)",
                                if m.unpriced() {
                                    "includes unpriced rows"
                                } else {
                                    "priced"
                                },
                                fmt::compact(m.in_out())
                            ),
                            fmt::usd(v),
                            if m.unpriced() {
                                "partial"
                            } else {
                                "list price"
                            }
                            .into(),
                        )
                    },
                ),
                actions(buttons),
            ]
        }
        Detail::Unpriced => {
            let mut flagged: Vec<&Model> = o
                .top_models
                .iter()
                .filter(|m| m.unpriced() || m.model.to_lowercase().contains("unknown"))
                .collect();
            flagged.sort_by(|a, b| b.all_tokens().total_cmp(&a.all_tokens()));
            vec![
                figures(
                    t,
                    vec![
                        (
                            "Unpriced tokens",
                            fmt::compact(o.unknown_model_tokens),
                            format!("{} tokens", fmt::number(o.unknown_model_tokens)),
                        ),
                        (
                            "Share of billable tokens",
                            share(o.unknown_model_tokens, o.all_tokens()),
                            "No list price, excluded from cost".into(),
                        ),
                        (
                            "Flagged models",
                            flagged.len().to_string(),
                            "Unknown or placeholder model names".into(),
                        ),
                    ],
                ),
                note(
                    t,
                    "These model rows include tokens on unknown or placeholder model names. Palinex does not invent a list price for them, so their cost is $0.00 and they lower token pricing coverage.",
                ),
                list(
                    flagged
                        .into_iter()
                        .map(|m| {
                            let name = m.model.clone();
                            item(
                                t,
                                Item {
                                    name: &m.model,
                                    bar: None,
                                    below: format!(
                                        "{} · {} turns",
                                        fmt::count(m.sessions, "session"),
                                        fmt::number(m.turns as f64)
                                    ),
                                    value: fmt::compact(m.all_tokens()),
                                    side: "tokens".into(),
                                },
                                Some(Box::new(move |app| open(app, Detail::Model(name.clone())))),
                            )
                        })
                        .collect(),
                ),
                actions([
                    to(t, "Pricing model", true, Detail::Pricing),
                    page(t, "Open settings", false, Route::Settings),
                ]),
            ]
        }
        Detail::Model(name) => {
            let Some(m) = o.top_models.iter().find(|m| m.model == *name) else {
                return vec![note(t, "No usage in this period.")];
            };
            let tokens: f64 = o.top_models.iter().map(Model::in_out).sum();
            let mut out = vec![
                row()
                    .center_y()
                    .gap(8.0)
                    .child(dot(models::color(t.dark, name)))
                    .child(widgets::body(t, models::family(name).label())),
                figures(
                    t,
                    vec![
                        (
                            "Est. API-equiv cost",
                            fmt::usd(m.estimated_cost_usd),
                            format!(
                                "{} of cost in scope",
                                share(m.estimated_cost_usd, o.estimated_cost_usd)
                            ),
                        ),
                        (
                            "Tokens (in + out)",
                            fmt::compact(m.in_out()),
                            format!("{} of tokens (in + out)", share(m.in_out(), tokens)),
                        ),
                        (
                            "Cache tokens",
                            fmt::compact(m.cache()),
                            format!(
                                "{} read · {} write",
                                fmt::compact(m.cache_read_tokens),
                                fmt::compact(m.cache_write_tokens)
                            ),
                        ),
                        (
                            "Sessions / turns",
                            format!(
                                "{} / {}",
                                fmt::number(m.sessions as f64),
                                fmt::number(m.turns as f64)
                            ),
                            "Sessions with usage rows in scope".into(),
                        ),
                    ],
                ),
                head(
                    t,
                    "Token breakdown",
                    caption(
                        t,
                        if m.unpriced() {
                            "Includes unpriced rows"
                        } else {
                            "List priced"
                        },
                    ),
                ),
                list(
                    [
                        Tokens::Input,
                        Tokens::Output,
                        Tokens::CacheReads,
                        Tokens::CacheWrites,
                    ]
                    .into_iter()
                    .map(|k| fact(t, k.label(), fmt::number(k.of(m))))
                    .collect(),
                ),
            ];
            if m.unpriced() {
                out.push(note(t, "This model row includes tokens on unknown or placeholder model names. Those tokens are excluded from cost."));
            }
            out.push(actions([
                to(t, "Back to cost", true, Detail::Cost),
                to(t, "Back to tokens", false, Detail::Tokens),
                to(t, "Pricing model", false, Detail::Pricing),
                every("Open sessions", false),
            ]));
            out
        }
        Detail::Tool(name) => {
            let Some(x) = o.top_tools.iter().find(|x| x.tool_name == *name) else {
                return vec![note(t, "No tool activity indexed yet.")];
            };
            let calls: f64 = o.top_tools.iter().map(|x| x.calls).sum();
            let rate = format!("{:.1}%", x.error_rate());
            vec![
                figures(
                    t,
                    vec![
                        (
                            "Tool calls",
                            fmt::number(x.calls),
                            format!("{} of calls in the top-tools table", share(x.calls, calls)),
                        ),
                        (
                            "Tool errors",
                            fmt::number(x.errors),
                            format!("{rate} error rate"),
                        ),
                        (
                            "Successful calls (implied)",
                            fmt::number((x.calls - x.errors).max(0.0)),
                            "Calls without an error signal".into(),
                        ),
                    ],
                ),
                head(t, "Call breakdown", push()),
                list(vec![
                    fact(t, "Calls", fmt::number(x.calls)),
                    fact(t, "Errors", fmt::number(x.errors)),
                    fact(t, "Error rate", rate),
                ]),
                actions([
                    to(t, "All tool calls", true, Detail::ToolCalls),
                    to(t, "Tool errors", false, Detail::ToolErrors),
                ]),
            ]
        }
    }
}

fn fact(t: &Theme, name: &str, value: String) -> El {
    item(
        t,
        Item {
            name,
            bar: None,
            below: String::new(),
            value,
            side: String::new(),
        },
        None,
    )
}
