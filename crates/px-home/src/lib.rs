//! Home: what the agents cost, and what needs attention.

mod data;
mod detail;
mod parts;
mod usage;

use std::collections::HashSet;
use std::rc::Rc;

use px_ui::chart::{Style, Usage as Chart};
use px_ui::route::{CompareTab, DoctorTab, WorkTab};
use px_ui::theme::{digits, size};
use px_ui::widgets::{self, Look};
use px_ui::{App, Route, Screen, Theme, count, doctor, fmt, icons, motion};
use rune::{Cx, El, Tx, col, el, row, text};
use serde::Deserialize;
use serde_json::json;

use data::{Hourly, Overview, Project, Session, Status, plain_title};
pub use detail::{Detail, Tokens};
use parts::{action, bar, caption, cell, columns, dot, kept, line, link, linked, monogram, push};
pub use usage::{Group, Metric};
use usage::{Input, Step, Usage, share};

#[derive(Default)]
pub struct HomeState {
    pub group: Group,
    pub metric: Metric,
    /// Agents or models that the chart leaves out.
    pub hidden: HashSet<String>,
    pub by_time: bool,
    pub all_models: bool,
    /// Agents that show their models.
    pub open: HashSet<String>,
    pub detail: Option<Detail>,
    pub handoff_busy: bool,
    pub scan_busy: bool,
}

const CARDS_HIDDEN: &str = "next_cards_hidden";

pub fn view(app: &App, cx: &mut Cx<App>) -> Screen {
    let t = &*Theme::of(app, cx);
    let still = cx.system_reduced_motion();
    let none = HomeState::default();
    let s = app.slot::<HomeState>().unwrap_or(&none);
    let (range, custom) = (&*app.prefs.range, app.prefs.custom_range.as_ref());
    let today = chrono::Utc::now().date_naive();
    let path = format!("/api/overview?{}", app.prefs.range_params());
    let overview = app.query::<Overview>(&path);
    let status = app.query::<Status>("/api/status").data;
    let projects = app.query::<Vec<Project>>("/api/projects");

    let dates = usage::period_dates(range, custom, today);
    let mut page = vec![
        row()
            .key("range")
            .w_full()
            .flex_wrap()
            .gaps(8.0, 14.0)
            .center_y()
            .child(widgets::range_picker(t, app))
            .child(widgets::muted(t, dates)),
    ];
    let mut layer = Vec::new();

    let nothing = |st: &Status| {
        overview
            .data
            .as_ref()
            .is_some_and(|o| o.total_sessions == 0)
            && projects.data.as_ref().is_some_and(|p| p.is_empty())
            && st.sources.iter().all(|x| x.sessions == 0)
    };
    // Numbers from half of a first scan look final, so Home waits for the end.
    let first = status
        .as_deref()
        .filter(|st| st.first_scan_running() || nothing(st));
    if let Some(st) = first {
        page.push(first_run(t, st, s.scan_busy).key("first run"));
    }
    let guide_on = !app.prefs.guide_hidden && status.is_some();
    if let Some(st) = status
        .as_deref()
        .filter(|st| !st.scanning() && (first.is_some() || guide_on))
    {
        page.extend(
            st.unread_wsl()
                .map(|d| wsl(t, &d.name, s.scan_busy).key(format!("wsl {}", d.name))),
        );
    }
    if let Some(st) = status.as_deref().filter(|_| guide_on) {
        page.push(guide(t, st).key("guide"));
    }
    if first.is_some() {
        return widgets::page(t, "home", page).into();
    }

    if let (None, Some(error)) = (&overview.data, &overview.error) {
        page.push(widgets::failed(t, error, path).key("failed"));
        return widgets::page(t, "home", page).into();
    }
    let Some(o) = overview.data else {
        page.extend(
            [120.0, 420.0, 96.0].map(|h| widgets::card_loading(t, h).key(format!("loading {h}"))),
        );
        return widgets::page(t, "home", page).into();
    };

    if app.prefs.other.get(CARDS_HIDDEN).is_none_or(|v| v != true) {
        let latest = |list: &[Project]| {
            list.iter()
                .max_by(|a, b| a.last_active.cmp(&b.last_active))
                .cloned()
        };
        let project = latest(if range == "all" || o.top_projects.is_empty() {
            projects.data.as_ref().map_or(&[], |p| p)
        } else {
            &o.top_projects
        });
        page.push(next(t, app, project.filter(|_| !guide_on), s.handoff_busy).key("next"));
    }

    let by_hour = range == "24h";
    let hour_path = format!("/api/usage/hourly?{}", app.prefs.range_params());
    let hourly = by_hour.then(|| app.query::<Hourly>(&hour_path));
    let hours = hourly.as_ref().and_then(|h| h.data.as_ref());
    let u = usage::usage(
        t,
        Input {
            overview: &o,
            hourly: hours,
            status: status.as_ref(),
            by_hour,
            group: s.group,
            metric: s.metric,
            hidden: &s.hidden,
        },
    );
    let note = hourly.as_ref().map(|h| match (&h.data, &h.error) {
        (Some(h), _) => hour_note(h),
        (None, Some(e)) => e.message.clone(),
        _ => "Loading hourly usage…".into(),
    });
    let lines = app.prefs.chart_style == "lines";
    let sorted = |names: &HashSet<String>| {
        let mut names: Vec<String> = names.iter().cloned().collect();
        names.sort();
        names
    };
    let version = (
        u.version,
        o.total_sessions,
        lines,
        (s.group as usize, s.metric as usize),
        (sorted(&s.open), sorted(&s.hidden)),
        &note,
    );
    page.push(kept(t, "home usage card", version, || {
        usage_card(t, &o, &u, s, lines, note.clone(), still).key("usage")
    }));
    page.push(kept(t, "home totals", Rc::as_ptr(&o) as usize, || {
        totals(t, &o)
    }));
    if !u.shares.is_empty() {
        page.push(kept(t, "home shares", u.version, || {
            shares(t, &u, s.metric)
        }));
    }
    page.push(kept(
        t,
        "home breakdown",
        (u.version, s.by_time, s.all_models),
        || breakdown(t, &o, &u, s),
    ));
    let recent = app.query::<Vec<Session>>("/api/sessions?limit=6");
    page.push(
        row()
            .key("tools and sessions")
            .w_full()
            .flex_wrap()
            .gaps(18.0, 18.0)
            .items_start()
            .child(tools(t, &o).flex_basis(380.0).grow(1.0).w(0.0).min_w(320.0))
            .child(
                sessions(t, &recent, status.as_deref())
                    .flex_basis(380.0)
                    .grow(1.0)
                    .w(0.0)
                    .min_w(320.0),
            ),
    );
    page.push(kept(t, "home projects", Rc::as_ptr(&o) as usize, || {
        project_table(t, &o)
    }));

    if let Some(detail) = &s.detail {
        layer.extend(detail::drawer(
            t,
            app,
            &o,
            status.as_deref(),
            detail,
            usage::scope(range, custom, today),
        ));
    }
    Screen {
        body: widgets::page(t, "home", page),
        layer,
    }
}

fn state(app: &mut App) -> &mut HomeState {
    app.slot_mut()
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Scanned {
    files_scanned: i64,
    sessions_indexed: i64,
    errors: Vec<serde_json::Value>,
}

fn scan(app: &mut App, wsl: Option<&str>) {
    state(app).scan_busy = true;
    let path = wsl.map_or("/api/scan".into(), |name| {
        format!("/api/scan?wsl={}", px_ui::api::encode(name))
    });
    app.api
        .post::<Scanned>(path, &json!({}), |app, tx, answer| {
            state(app).scan_busy = false;
            match answer {
                Ok(a) => app.toast(
                    format!(
                        "Scan done: {} read, {} updated.",
                        fmt::count(a.files_scanned, "file"),
                        fmt::count(a.sessions_indexed, "session")
                    ),
                    !a.errors.is_empty(),
                    tx,
                ),
                Err(e) => app.toast(format!("Scan failed: {}", e.message), true, tx),
            }
            app.api.refresh("");
        });
    app.api.refresh("/api/status");
}

fn first_run(t: &Theme, st: &Status, busy: bool) -> El {
    let scanning = st.scanning() || busy;
    let title = match st.scan_error() {
        _ if scanning => "Reading your agent history…",
        Some(_) => "Palinex could not read your agent history",
        None if st.sources.iter().any(|x| x.detected) => "No sessions read yet",
        None => "No agent history found yet",
    };
    let help = match st.scan_error() {
        _ if scanning => format!("{} read so far. A long history can take several minutes. Your usage appears here when the scan is done.", fmt::count(st.sources.iter().map(|x| x.sessions).sum(), "session")),
        Some(error) => error.into(),
        None => "Palinex reads the logs that coding agents already keep on this computer. If you just installed an agent, use it once, then scan again.".into(),
    };
    let chips = st.sources.iter().map(|x| {
        let found = x.detected && x.enabled;
        let state = match x {
            x if !x.enabled => "off".into(),
            x if !x.detected => "not found".into(),
            x if x.last_scanned_at.is_some() => fmt::count(x.sessions, "session"),
            _ if !scanning => "found".into(),
            x if x.sessions > 0 => format!("reading, {}", fmt::count(x.sessions, "session")),
            _ => "waiting".into(),
        };
        row()
            .h(30.0)
            .px(11.0)
            .gap(8.0)
            .center_y()
            .radius(9.0)
            .border(1.0, if found { t.border_strong } else { t.border })
            .child(text(st.label(&x.name)).font(size::SMALL).color(if found {
                t.text
            } else {
                t.muted
            }))
            .child(caption(t, &state))
    });
    let mut card = widgets::card(t)
        .padding(26.0)
        .child(widgets::title(t, title))
        .child(widgets::body(t, help).max_w(640.0))
        .child(row().w_full().flex_wrap().gaps(8.0, 8.0).children(chips));
    if !scanning {
        let label = if st.scan_error().is_some() {
            "Try again"
        } else {
            "Scan now"
        };
        card = card.child(row().child(action(t, label, true, |app, _| scan(app, None))));
    }
    card.child(linked(
        t,
        "Your logs stay on this computer. You can turn an agent off in [Settings].",
        |app| app.go(Route::Settings),
    ))
}

fn wsl(t: &Theme, name: &str, busy: bool) -> El {
    let distro = name.to_string();
    let start = widgets::button(
        t,
        &format!("wsl {name}"),
        "Start and read",
        Look::Plain,
        move |app, _| scan(app, Some(&distro)),
    )
    .disabled(busy);
    widgets::card(t).child(row().w_full().center_y().gap(14.0).child(col().grow(1.0).w(0.0).gap(3.0)
        .child(widgets::strong(t, format!("{name} (WSL) is not running.")))
        .child(widgets::body(t, "If you use coding agents there, Palinex can start it and read their history."))).child(start))
}

fn step(t: &Theme, number: usize, title: &str, content: El) -> El {
    row()
        .items_start()
        .gap(12.0)
        .child(
            row()
                .size(22.0, 22.0)
                .center()
                .radius(11.0)
                .fill(t.accent_soft)
                .child(caption(t, &number.to_string()).color(t.accent)),
        )
        .child(
            col()
                .grow(1.0)
                .w(0.0)
                .gap(4.0)
                .child(widgets::strong(t, title))
                .child(content),
        )
}

fn guide(t: &Theme, st: &Status) -> El {
    let hide = widgets::icon_button(
        t,
        "hide guide",
        &icons::CLOSE,
        "Hide the guide",
        |app, tx| {
            app.set_prefs(|p| p.guide_hidden = true);
            app.toast(
                "Guide hidden. You can show it again in Settings.",
                false,
                tx,
            );
        },
    );
    let steps = el().w_full().gaps(18.0, 24.0).equal_columns(2).children([
        step(t, 1, "See what your agents cost", linked(t, "Home shows tokens and estimated cost for each agent and model. [Trends] compares periods.", |app| app.go(Route::Trends))),
        step(t, 2, "Continue work in a new session", linked(t, "Open a project in [Work] and copy its handoff. Paste it as the first message to your next agent.", |app| app.go(Route::Work { project: None, tab: WorkTab::Overview }))),
        step(t, 3, "Fix what keeps going wrong", linked(t, "[Doctor] lists problems that repeat in your sessions, with a fix for each.", |app| app.go(Route::Doctor(DoctorTab::Fixes)))),
        step(t, 4, "Find the best model for your work", linked(t, "[Compare models] gives the same tasks to several models and checks the answers.", |app| app.go(Route::Compare(CompareTab::Run)))),
    ]);
    let mut card = widgets::section(t, "How to use Palinex", Some(hide))
        .child(steps)
        .transition(motion::row());
    let commands: Vec<_> = st
        .agent_commands
        .iter()
        .filter(|c| {
            st.sources
                .iter()
                .any(|x| x.name == c.source && x.detected && x.enabled)
        })
        .collect();
    if !commands.is_empty() {
        let rows = commands.into_iter().map(|c| {
            let (agent, command) = (c.agent.clone(), c.command.clone());
            let copy = widgets::button(
                t,
                &format!("copy {}", c.agent),
                "Copy",
                Look::Plain,
                move |_, tx| {
                    let agent = agent.clone();
                    tx.copy_then(command.clone(), move |app: &mut App, done, tx| match done {
                        Ok(()) => app.toast(
                            format!("Copied. Run it in your project folder, then restart {agent}."),
                            false,
                            tx,
                        ),
                        Err(_) => {
                            app.toast("Could not copy. Select the command and copy it.", true, tx)
                        }
                    });
                },
            )
            .label(format!("Copy the command for {}", c.agent));
            row()
                .w_full()
                .center_y()
                .gap(12.0)
                .child(widgets::muted(t, c.agent.clone()).w(100.0))
                .child(
                    row()
                        .grow(1.0)
                        .w(0.0)
                        .h(32.0)
                        .px(10.0)
                        .center_y()
                        .radius(8.0)
                        .fill(t.hover)
                        .child(
                            text(c.command.clone())
                                .font(size::SMALL.mono())
                                .color(t.text_2)
                                .selectable(true)
                                .truncate(),
                        ),
                )
                .child(copy)
        });
        card = card.child(step(t, 5, "Let your agent ask Palinex", col().w_full().gap(8.0)
            .child(widgets::body(t, "Run the command in your project folder, then restart the agent. It can then look up the project context and earlier fixes itself. Put the Palinex file in its final place first, because moving it breaks the connection."))
            .children(rows)));
    }
    card
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Handoff {
    markdown: String,
}

fn copy_handoff(app: &mut App, id: i64) {
    state(app).handoff_busy = true;
    app.api.post::<Handoff>(
        format!("/api/projects/{id}/context-handoff"),
        &json!({ "budget": "standard" }),
        move |app, tx, answer| {
            state(app).handoff_busy = false;
            match answer {
                Ok(handoff) => {
                    tx.copy_then(
                        handoff.markdown,
                        move |app: &mut App, done, tx| match done {
                            Ok(()) => app.toast("Handoff copied to clipboard.", false, tx),
                            Err(_) => app.go(Route::Work {
                                project: Some(id),
                                tab: WorkTab::Handoff,
                            }),
                        },
                    )
                }
                Err(e) => app.toast(
                    format!("Could not generate handoff: {}", e.message),
                    true,
                    tx,
                ),
            }
        },
    );
}

/// The introduction and what to do next.
fn next(t: &Theme, app: &App, project: Option<Project>, busy: bool) -> El {
    let hide = widgets::icon_button(
        t,
        "hide cards",
        &icons::CLOSE,
        "Hide this part",
        |app, tx| {
            app.set_prefs(|p| drop(p.other.insert(CARDS_HIDDEN.into(), true.into())));
            app.toast("Hidden. You can show it again in Settings.", false, tx);
        },
    );
    let card = |label: &str, title: El, note: String, button: El| {
        row()
            .w_full()
            .center_y()
            .gap(14.0)
            .padding(16.0)
            .radius(14.0)
            .fill(t.surface)
            .border(1.0, t.border)
            .child(
                col()
                    .grow(1.0)
                    .w(0.0)
                    .gap(4.0)
                    .child(caption(t, label))
                    .child(title)
                    .child(widgets::muted(t, note).truncate()),
            )
            .child(button)
    };
    let mut cards = Vec::new();
    if let Some(p) = project {
        let id = p.id;
        let note = format!(
            "{} · last active {}",
            fmt::count(p.sessions, "session"),
            p.last_active.as_deref().map_or("unknown".into(), fmt::ago)
        );
        let copy = widgets::button(
            t,
            "copy handoff",
            if busy { "Preparing…" } else { "Copy handoff" },
            Look::Plain,
            move |app, _| copy_handoff(app, id),
        )
        .disabled(busy);
        cards.push(card(
            "Hand over your work",
            link(t, "next project", &plain_title(&p.name), move |app, _| {
                app.go(Route::project(id))
            }),
            note,
            copy,
        ));
    }
    let found = doctor::known(app);
    let (headline, note, label) = match &found.problems {
        Some(list) => {
            let urgent = list.iter().filter(|p| p.urgent).count() as i64;
            let title = if urgent > 0 {
                format!("{} to fix", fmt::count(urgent, "problem"))
            } else {
                "Nothing urgent".into()
            };
            (
                title,
                list.first().map(|p| p.title.clone()),
                if urgent > 0 {
                    "See the fixes"
                } else {
                    "Open Doctor"
                },
            )
        }
        None if found.loading => ("Checking your history…".into(), None, "Open Doctor"),
        None => ("Nothing urgent".into(), None, "Open Doctor"),
    };
    let open = |app: &mut App, _: &mut Tx| app.go(Route::Doctor(DoctorTab::Fixes));
    let note = note.unwrap_or_else(|| "Finds what keeps going wrong, and how to fix it.".into());
    cards.push(card(
        "Doctor",
        link(t, "next doctor", &headline, open),
        note,
        widgets::button(t, "open doctor", label, Look::Plain, open),
    ));
    col().w_full().gap(10.0).transition(motion::row())
        .child(row().w_full().center_y().gap(12.0).child(widgets::body(t, "See what your coding agents cost, find the best model for your work, and hand work to the next agent.").grow(1.0).w(0.0)).child(hide))
        .child(el().w_full().gaps(12.0, 12.0).auto_fit_columns(330.0).children(cards))
}

fn hour_note(h: &Hourly) -> String {
    let mut out = "Hours are in your local time.".to_string();
    if let Some(from) = &h.shortened_to {
        out += &format!(" Showing the latest 31 days, from {from}.");
    }
    if h.untimed_tokens > 0.0 {
        out += &format!(
            " {} tokens have no recorded time and are not shown.",
            fmt::compact(h.untimed_tokens)
        );
    }
    out
}

fn toggle(app: &mut App, name: &str) {
    let hidden = &mut state(app).hidden;
    if !hidden.remove(name) {
        hidden.insert(name.into());
    }
}

fn usage_card(
    t: &Theme,
    o: &Overview,
    u: &Usage,
    s: &HomeState,
    lines: bool,
    note: Option<String>,
    still: bool,
) -> El {
    let (metric, cost) = (s.metric, s.metric == Metric::Cost);
    let summary = col()
        .flex_basis(300.0)
        .grow(1.0)
        .min_w(300.0)
        .gap(14.0)
        .child(
            col()
                .gap(2.0)
                .child(
                    count::figure("home usage", metric as u64, u.total, still, move |v| {
                        metric.write(v)
                    })
                    .font(digits(size::FIGURE))
                    .color(t.text)
                    .w_full()
                    .h(36.0),
                )
                .child(
                    row()
                        .center_y()
                        .child(link(
                            t,
                            "sessions",
                            &fmt::count(o.total_sessions, "session"),
                            |app, _| detail::open(app, Detail::Sessions),
                        ))
                        .child(widgets::muted(
                            t,
                            if cost {
                                " · API list-price estimate"
                            } else {
                                " · all processed tokens"
                            },
                        )),
                ),
        )
        .child(
            col()
                .w_full()
                .gap(4.0)
                .children(u.agents.iter().map(|a| agent(t, a, u.total, s))),
        );

    let picks = row()
        .flex_wrap()
        .gaps(8.0, 8.0)
        .child(widgets::segmented(
            t,
            "group",
            &["Agent", "Model"],
            s.group as usize,
            |app, i, _| {
                let s = state(app);
                s.group = if i == 0 { Group::Agent } else { Group::Model };
                s.hidden.clear();
            },
        ))
        .child(widgets::segmented(
            t,
            "style",
            &["Bars", "Lines"],
            lines.into(),
            |app, i, _| app.set_prefs(|p| p.chart_style = ["bars", "lines"][i].into()),
        ))
        .child(widgets::segmented(
            t,
            "metric",
            &["Cost", "Tokens"],
            s.metric as usize,
            |app, i, _| state(app).metric = if i == 0 { Metric::Cost } else { Metric::Tokens },
        ));
    let title = u.step.title(s.metric);
    let height = (18.0 + 60.0 * u.agents.len() as f32).clamp(270.0, 420.0);
    let mut plot = col()
        .flex_basis(480.0)
        .grow(1000.0)
        .min_w(450.0)
        .gap(14.0)
        .child(
            row()
                .w_full()
                .flex_wrap()
                .gaps(8.0, 12.0)
                .center_y()
                .justify_between()
                .child(widgets::heading(t, title.clone()))
                .child(picks),
        );
    plot = if u.times.is_empty() {
        plot.child(row().w_full().h(height).center().child(widgets::muted(
            t,
            if note.as_deref() == Some("Loading hourly usage…") {
                ""
            } else {
                "No usage in this period."
            },
        )))
    } else {
        let style = if lines { Style::Lines } else { Style::Bars };
        plot.child(
            Chart::new("home usage", &u.chart)
                .style(style)
                .height(height)
                .label(&title)
                .build(t),
        )
    };
    if s.group == Group::Model {
        plot = plot.child(
            row()
                .w_full()
                .flex_wrap()
                .gaps(4.0, 6.0)
                .children(u.legend.iter().map(|l| {
                    let (name, off) = (l.name.clone(), s.hidden.contains(&l.name));
                    row()
                        .key(format!("legend {name}"))
                        .role("button")
                        .label(l.label.clone())
                        .focusable(true)
                        .h(26.0)
                        .px(8.0)
                        .gap(7.0)
                        .center_y()
                        .radius(7.0)
                        .hover(t.hover)
                        .opacity(if off { 0.4 } else { 1.0 })
                        .on_press(move |app: &mut App, _: &mut Tx| toggle(app, &name))
                        .child(dot(l.color))
                        .child(text(l.label.clone()).font(size::SMALL).color(t.text_2))
                })),
        );
    }
    if let Some(note) = note {
        plot = plot.child(widgets::muted(t, note).wrap());
    }
    widgets::card(t).child(
        row()
            .w_full()
            .flex_wrap()
            .gaps(24.0, 32.0)
            .items_start()
            .child(summary)
            .child(plot),
    )
}

/// An agent with its share. The dot hides it in the chart, the rest opens its
/// models.
fn agent(t: &Theme, a: &usage::Agent, total: f64, s: &HomeState) -> El {
    let cost = s.metric == Metric::Cost;
    let about = |value: f64, tokens: f64, usd: f64| {
        let part = share(value, total);
        if cost {
            format!("{part} of cost · {} tokens", fmt::compact(tokens))
        } else {
            format!("{part} of tokens · {}", fmt::usd(usd))
        }
    };
    let (source, name) = (a.source.clone(), a.source.clone());
    let open = s.open.contains(&a.source);
    let off = s.group == Group::Agent && s.hidden.contains(&a.source);
    let mark = row()
        .key("mark")
        .role("button")
        .label(format!("Show or hide {} in the chart", a.label))
        .focusable(true)
        .size(26.0, 26.0)
        .center()
        .radius(8.0)
        .hover(t.selected)
        .disabled(s.group != Group::Agent)
        .on_press(move |app: &mut App, _: &mut Tx| toggle(app, &source))
        .child(dot(a.color));
    let turn = if open {
        std::f32::consts::FRAC_PI_2
    } else {
        0.0
    };
    let head = row()
        .key("head")
        .role("button")
        .label(format!("Models of {}", a.label))
        .focusable(true)
        .grow(1.0)
        .w(0.0)
        .py(7.0)
        .px(6.0)
        .gap(8.0)
        .center_y()
        .radius(8.0)
        .hover(t.hover)
        .on_press(move |app: &mut App, _: &mut Tx| {
            let open = &mut state(app).open;
            if !open.remove(&name) {
                open.insert(name.clone());
            }
        })
        .child(
            col()
                .grow(1.0)
                .w(0.0)
                .gap(3.0)
                .child(
                    row()
                        .w_full()
                        .items_baseline()
                        .gap(7.0)
                        .child(widgets::strong(t, a.label.clone()).shrink().truncate())
                        .child(caption(t, &fmt::count(a.models.len() as i64, "model")))
                        .child(push())
                        .child(
                            text(s.metric.write(a.value))
                                .font(digits(size::STRONG))
                                .color(t.text),
                        ),
                )
                .child(widgets::muted(t, about(a.value, a.tokens, a.cost)).truncate()),
        )
        .child(
            icons::icon(&icons::CHEVRON_RIGHT, 14.0, t.muted)
                .rotate(turn)
                .rotate_motion(motion::SNAP),
        );
    let models = col()
        .key("models")
        .w_full()
        .pl(34.0)
        .pr(28.0)
        .animated_height_auto(open, motion::REFLOW)
        .children(a.models.iter().filter(|_| open).map(|m| {
            let name = m.name.clone();
            col()
                .key(format!("model {name}"))
                .role("button")
                .label(name.clone())
                .focusable(true)
                .w_full()
                .py(6.0)
                .px(6.0)
                .gap(3.0)
                .radius(8.0)
                .hover(t.hover)
                .on_press(move |app: &mut App, _: &mut Tx| {
                    detail::open(app, Detail::Model(name.clone()))
                })
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(7.0)
                        .child(dot(m.color))
                        .child(
                            text(m.name.clone())
                                .font(size::SMALL)
                                .color(t.text_2)
                                .grow(1.0)
                                .w(0.0)
                                .truncate(),
                        )
                        .child(
                            text(s.metric.write(m.value))
                                .font(digits(size::SMALL))
                                .color(t.text),
                        ),
                )
                .child(caption(t, &about(m.value, m.tokens, m.cost)).truncate())
        }));
    col()
        .key(format!("agent {}", a.source))
        .w_full()
        .opacity(if off { 0.45 } else { 1.0 })
        .child(row().w_full().center_y().child(mark).child(head))
        .child(models)
}

fn totals(t: &Theme, o: &Overview) -> El {
    let all = [
        (
            "Processed tokens",
            fmt::compact(o.all_tokens()),
            Detail::Tokens,
        ),
        (
            "Cached input",
            fmt::compact(o.total_cache_read_tokens),
            Detail::Kind(Tokens::CacheReads),
        ),
        (
            "Cache writes",
            fmt::compact(o.total_cache_write_tokens),
            Detail::Kind(Tokens::CacheWrites),
        ),
        (
            "Uncached input",
            fmt::compact(o.total_input_tokens),
            Detail::Kind(Tokens::Input),
        ),
        (
            "Output",
            fmt::compact(o.total_output_tokens),
            Detail::Kind(Tokens::Output),
        ),
        (
            "Tool calls",
            fmt::number(o.total_tool_calls),
            Detail::ToolCalls,
        ),
    ];
    widgets::section(t, "Totals", None).child(
        el().w_full()
            .gaps(6.0, 6.0)
            .auto_fit_columns(150.0)
            .children(all.into_iter().map(|(name, value, detail)| {
                col()
                    .key(format!("total {name}"))
                    .role("button")
                    .label(format!("Open details for {name}"))
                    .focusable(true)
                    .padding(10.0)
                    .gap(3.0)
                    .radius(10.0)
                    .hover(t.hover)
                    .on_press(move |app: &mut App, _: &mut Tx| detail::open(app, detail.clone()))
                    .child(widgets::muted(t, name))
                    .child(text(value).font(digits(size::TITLE)).color(t.text))
            })),
    )
}

fn shares(t: &Theme, u: &Usage, metric: Metric) -> El {
    let parts = u.shares.iter().map(|x| {
        el().h(10.0)
            .min_w(3.0)
            .w(0.0)
            .grow(x.percent as f32)
            .fill(x.color)
    });
    let legend = u.shares.iter().map(|x| {
        row()
            .center_y()
            .gap(7.0)
            .child(dot(x.color))
            .child(widgets::muted(t, x.label.clone()))
            .child(
                text(share(x.percent, 100.0))
                    .font(digits(size::SMALL))
                    .color(t.text),
            )
    });
    widgets::section(
        t,
        if metric == Metric::Cost {
            "Cost by agent"
        } else {
            "Tokens by type"
        },
        None,
    )
    .child(
        row()
            .w_full()
            .gap(2.0)
            .radius(5.0)
            .clip_soft(0.0)
            .children(parts),
    )
    .child(row().w_full().flex_wrap().gaps(8.0, 18.0).children(legend))
}

fn breakdown(t: &Theme, o: &Overview, u: &Usage, s: &HomeState) -> El {
    let picker = widgets::segmented(
        t,
        "breakdown",
        &["Model", u.step.label()],
        s.by_time.into(),
        |app, i, _| state(app).by_time = i == 1,
    );
    let mut card = widgets::section(t, "Breakdown", Some(picker));
    if s.by_time {
        card = card.child(by_time(t, u, s.metric));
    } else {
        let shown = if s.all_models {
            u.models.len()
        } else {
            u.models.len().min(10)
        };
        card = card.child(
            col()
                .w_full()
                .child(columns(
                    t,
                    "Model",
                    &[
                        ("Cost", 82.0),
                        ("Share", 62.0),
                        ("Tokens", 74.0),
                        ("Sessions", 66.0),
                    ],
                ))
                .children(u.models[..shown].iter().map(|r| {
                    let (m, name) = (&r.model, r.model.model.clone());
                    let cost = if m.unpriced() && m.estimated_cost_usd == 0.0 {
                        "Unpriced".into()
                    } else {
                        fmt::usd(m.estimated_cost_usd)
                    };
                    line(t, format!("breakdown {name}"), &m.model, move |app, _| {
                        detail::open(app, Detail::Model(name.clone()))
                    })
                    .child(
                        col()
                            .grow(1.0)
                            .w(0.0)
                            .py(6.0)
                            .gap(6.0)
                            .child(
                                row()
                                    .w_full()
                                    .center_y()
                                    .gap(8.0)
                                    .child(dot(r.color))
                                    .child(
                                        text(m.model.clone())
                                            .font(size::BODY)
                                            .color(t.text)
                                            .grow(1.0)
                                            .w(0.0)
                                            .truncate(),
                                    ),
                            )
                            .child(bar(t, r.bar, r.color)),
                    )
                    .child(cell(82.0, cost, t.text))
                    .child(cell(62.0, share(r.value, u.total), t.text_2))
                    .child(cell(74.0, fmt::compact(m.all_tokens()), t.text_2))
                    .child(cell(
                        66.0,
                        fmt::number(m.sessions as f64),
                        t.text_2,
                    ))
                })),
        );
        if u.models.is_empty() {
            card = card.child(widgets::muted(t, "No model usage recorded in this period."));
        }
        if u.models.len() > 10 {
            let label = if s.all_models {
                "Show fewer".into()
            } else {
                format!("Show all {} models", u.models.len())
            };
            card = card.child(row().px(8.0).child(link(t, "all models", &label, |app, _| {
                let s = state(app);
                s.all_models = !s.all_models;
            })));
        }
    }
    let mut note = row()
        .w_full()
        .px(8.0)
        .flex_wrap()
        .gaps(4.0, 8.0)
        .center_y()
        .child(widgets::muted(
            t,
            "Cost is an estimate from public API prices, not your bill.",
        ));
    if o.unknown_model_tokens > 0.0 {
        note = note.child(link(
            t,
            "unpriced",
            &format!(
                "{} tokens have no known price.",
                fmt::compact(o.unknown_model_tokens)
            ),
            |app, _| detail::open(app, Detail::Unpriced),
        ));
    }
    card.child(note)
}

/// Rows of the time table on the page. A long history by day stays short.
const TIMES: usize = 60;

fn by_time(t: &Theme, u: &Usage, metric: Metric) -> El {
    // Six agents fit beside the totals; the chart shows the others.
    let agents = &u.agents[..u.agents.len().min(6)];
    let (wide, side) = (118.0, [("Cost", 82.0), ("Tokens", 82.0)]);
    let names: Vec<(&str, f32)> = agents
        .iter()
        .map(|a| (a.label.as_str(), wide))
        .chain(side)
        .collect();
    let table = col()
        .w_full()
        .min_w(140.0 + (wide + 10.0) * agents.len() as f32 + 184.0)
        .child(columns(t, u.step.label(), &names))
        .children(u.times.iter().take(TIMES).map(|r| {
            r.agents[..agents.len()]
                .iter()
                .fold(
                    row().w_full().h(32.0).px(8.0).gap(10.0).center_y().child(
                        text(r.label.clone())
                            .font(size::BODY)
                            .color(t.text)
                            .grow(1.0)
                            .w(0.0),
                    ),
                    |line, v| {
                        line.child(cell(
                            wide,
                            if *v > 0.0 {
                                metric.write(*v)
                            } else {
                                "—".into()
                            },
                            t.text_2,
                        ))
                    },
                )
                .child(cell(82.0, fmt::usd(r.cost), t.text))
                .child(cell(82.0, fmt::compact(r.tokens), t.text_2))
        }));
    let mut out = col()
        .w_full()
        .gap(6.0)
        .child(el().w_full().scroll_x().child(table));
    if u.times.len() > TIMES {
        let unit = match u.step {
            Step::Hour => "hours",
            Step::Day => "days",
            Step::Week => "weeks",
            Step::Month => "months",
        };
        out = out.child(
            widgets::muted(
                t,
                format!("The newest {TIMES} of {} {unit}.", u.times.len()),
            )
            .px(8.0),
        );
    }
    out
}

fn tools(t: &Theme, o: &Overview) -> El {
    let card = widgets::section(t, "Tools", None);
    if o.top_tools.is_empty() {
        return card.child(widgets::muted(t, "No tool activity indexed yet."));
    }
    let peak = o.top_tools.iter().map(|x| x.calls).fold(1.0, f64::max);
    card.child(
        col()
            .w_full()
            .child(columns(
                t,
                "Tool",
                &[("Calls", 60.0), ("Error signals", 84.0)],
            ))
            .children(o.top_tools.iter().take(10).map(|x| {
                let name = x.tool_name.clone();
                line(t, format!("tool {name}"), &x.tool_name, move |app, _| {
                    detail::open(app, Detail::Tool(name.clone()))
                })
                .child(
                    col()
                        .grow(1.0)
                        .w(0.0)
                        .gap(6.0)
                        .child(
                            text(x.tool_name.clone())
                                .font(size::BODY)
                                .color(t.text)
                                .truncate(),
                        )
                        .child(bar(t, x.calls / peak, t.accent)),
                )
                .child(cell(60.0, fmt::number(x.calls), t.text))
                .child(cell(
                    84.0,
                    fmt::number(x.errors),
                    if x.errors > 0.0 { t.warn } else { t.muted },
                ))
            })),
    )
}

fn sessions(t: &Theme, answer: &px_ui::Query<Vec<Session>>, status: Option<&Status>) -> El {
    let all = link(t, "all recent", "All sessions", |app, _| {
        app.go(Route::Work {
            project: None,
            tab: WorkTab::Sessions,
        })
    });
    let card = widgets::section(t, "Recent sessions", Some(all));
    match (&answer.data, &answer.error) {
        (Some(list), _) if list.is_empty() => {
            card.child(widgets::muted(t, "No sessions indexed yet."))
        }
        (Some(list), _) => card.child(col().w_full().children(list.iter().map(|x| {
            let (id, title) = (
                x.id.clone(),
                plain_title(x.title.as_deref().unwrap_or(&x.id)),
            );
            let agent = status.map_or(x.source_name.as_str(), |st| st.label(&x.source_name));
            let about = [agent, x.project_name.as_deref().unwrap_or("No project")].join(" · ");
            line(t, format!("recent {id}"), &title, move |app, _| {
                app.go(Route::Session(id.clone()))
            })
            .py(7.0)
            .child(dot(t.agent(&x.source_name)))
            .child(
                col()
                    .grow(1.0)
                    .w(0.0)
                    .gap(3.0)
                    .child(
                        text(title.clone())
                            .font(size::BODY)
                            .color(t.text)
                            .truncate(),
                    )
                    .child(caption(t, &about).truncate()),
            )
            .child(
                col()
                    .items_end()
                    .gap(3.0)
                    .child(
                        text(fmt::usd(x.estimated_cost_usd))
                            .font(digits(size::BODY))
                            .color(t.text),
                    )
                    .child(caption(
                        t,
                        &x.started_at.as_deref().map_or("—".into(), fmt::ago),
                    )),
            )
        }))),
        (None, Some(error)) => card.child(widgets::failed(t, error, "/api/sessions?limit=6")),
        (None, None) => card.child(widgets::skeleton(t, 280.0, 240.0)),
    }
}

fn project_table(t: &Theme, o: &Overview) -> El {
    let all = link(t, "all projects", "All projects", |app, _| {
        app.go(Route::Work {
            project: None,
            tab: WorkTab::Overview,
        })
    });
    let card = widgets::section(t, "Projects", Some(all));
    if o.top_projects.is_empty() {
        return card.child(widgets::muted(t, "No projects indexed yet."));
    }
    card.child(
        col()
            .w_full()
            .child(columns(
                t,
                "Project",
                &[
                    ("Sessions", 70.0),
                    ("Tokens", 74.0),
                    ("Est. API-equiv cost", 124.0),
                ],
            ))
            .children(o.top_projects.iter().take(8).map(|p| {
                let (id, name) = (p.id, plain_title(&p.name));
                line(t, format!("project {id}"), &name, move |app, _| {
                    app.go(Route::Work {
                        project: Some(id),
                        tab: WorkTab::Sessions,
                    })
                })
                .min_h(40.0)
                .child(monogram(t, &p.name))
                .child(
                    text(name.clone())
                        .font(size::BODY)
                        .color(t.text)
                        .grow(1.0)
                        .w(0.0)
                        .truncate(),
                )
                .child(cell(70.0, fmt::number(p.sessions as f64), t.text_2))
                .child(cell(74.0, fmt::compact(p.total_tokens), t.text_2))
                .child(cell(124.0, fmt::usd(p.estimated_cost_usd), t.text))
            })),
    )
}
