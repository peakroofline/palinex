//! Where a small change could save repeated work.

use px_ui::theme::size;
use px_ui::widgets;
use px_ui::{App, Theme, float, fmt};
use rune::{El, Tx, col, row, text};
use serde::Deserialize;

use crate::patterns::{classification, limitations, session, workbench};
use crate::{Filter, caption, fact, filters, source_label};

#[derive(Default)]
pub struct OpportunitiesState {
    pub filter: Filter,
    pub section: String,
    pub open: Option<String>,
}

fn state(app: &mut App) -> &mut OpportunitiesState {
    app.slot_mut()
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Answer {
    sections: Vec<Section>,
    opportunities: Vec<Opportunity>,
    total: i64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Section {
    key: String,
    label: String,
    count: i64,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Opportunity {
    id: String,
    section: String,
    section_label: String,
    pattern_label: String,
    title: String,
    project_id: Option<i64>,
    project_name: Option<String>,
    projects_affected: Vec<String>,
    project_coverage: i64,
    frequency: i64,
    frequency_label: String,
    sessions_affected: i64,
    last_observed: Option<String>,
    classification: String,
    why_it_matters: String,
    suggested_intervention: String,
    verification_approach: String,
    limitations: Vec<String>,
    evidence: Vec<Seen>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Seen {
    session_id: Option<String>,
    source: Option<String>,
    date: Option<String>,
    note: Option<String>,
}

pub fn view(t: &Theme, app: &App, page: &mut Vec<El>, layer: &mut Vec<El>) {
    let none = OpportunitiesState::default();
    let s = app.slot::<OpportunitiesState>().unwrap_or(&none);
    page.push(filters(
        t,
        app,
        &s.filter,
        |app| &mut state(app).filter,
        layer,
    ));
    let path = format!("/api/opportunities?{}", s.filter.params(app, None));
    let answer = app.query::<Answer>(&path);
    let a = match (&answer.data, &answer.error) {
        (Some(a), _) => a,
        (None, Some(error)) => return page.push(widgets::failed(t, error, path)),
        (None, None) => return page.push(widgets::card_loading(t, 380.0)),
    };
    // Another period can have no such section.
    let section = a
        .sections
        .iter()
        .find(|x| x.key == s.section)
        .map_or("", |x| &x.key);
    let tab = |key: &str, label: String| {
        let (on, id) = (section == key, key.to_string());
        row()
            .key(format!("section {key}"))
            .role("tab")
            .label(label.clone())
            .focusable(true)
            .h(30.0)
            .px(11.0)
            .center()
            .radius(8.0)
            .hover(t.hover)
            .fill(if on {
                t.selected
            } else {
                t.selected.alpha(0.0)
            })
            .on_press(move |app: &mut App, _: &mut Tx| state(app).section = id.clone())
            .child(
                text(label)
                    .font(size::BODY)
                    .color(if on { t.text } else { t.muted }),
            )
    };
    page.push(
        row()
            .w_full()
            .flex_wrap()
            .gaps(4.0, 4.0)
            .child(tab("", format!("All  {}", a.total)))
            .children(
                a.sections
                    .iter()
                    .map(|x| tab(&x.key, format!("{}  {}", x.label, x.count))),
            ),
    );
    let shown: Vec<_> = a
        .opportunities
        .iter()
        .filter(|o| section.is_empty() || o.section == section)
        .collect();
    if shown.is_empty() {
        return page.push(widgets::card(t).child(widgets::empty(t, "No opportunities found", "No deterministic opportunities detected in this scope. Patterns are shown only when supporting evidence exists.", None)));
    }
    page.push(
        widgets::card(t)
            .padding(8.0)
            .gap(2.0)
            .children(shown.iter().map(|o| {
                let id = o.id.clone();
                let place = o.project_name.clone().unwrap_or_else(|| {
                    if o.projects_affected.len() > 1 {
                        format!("{} projects", o.projects_affected.len())
                    } else {
                        "Unlinked".into()
                    }
                });
                row()
                    .key(format!("opportunity {id}"))
                    .role("button")
                    .label(o.title.clone())
                    .focusable(true)
                    .w_full()
                    .px(12.0)
                    .py(11.0)
                    .gap(16.0)
                    .center_y()
                    .radius(10.0)
                    .hover(t.hover)
                    .on_press(move |app: &mut App, _: &mut Tx| state(app).open = Some(id.clone()))
                    .child(
                        col()
                            .grow(1.0)
                            .w(0.0)
                            .gap(4.0)
                            .child(widgets::strong(t, plain(&o.title)).wrap())
                            .child(caption(&format!("{} · {place}", o.pattern_label), t.muted)),
                    )
                    .child(
                        col()
                            .items_end()
                            .gap(4.0)
                            .child(widgets::muted(
                                t,
                                format!(
                                    "{} {}",
                                    fmt::number(o.frequency as f64),
                                    o.frequency_label
                                ),
                            ))
                            .child(caption(
                                &format!(
                                    "{} · {}",
                                    fmt::count(o.sessions_affected, "session"),
                                    o.last_observed.as_deref().unwrap_or("date unknown")
                                ),
                                t.muted,
                            )),
                    )
            })),
    );
    if let Some(o) = a
        .opportunities
        .iter()
        .find(|o| Some(&o.id) == s.open.as_ref())
    {
        layer.extend(float::drawer(
            t,
            "opportunity",
            &format!("{} · {}", o.pattern_label, o.section_label),
            &plain(&o.title),
            Some(scope(o)),
            detail(t, app, o),
            |app, _| state(app).open = None,
        ));
    }
}

fn plain(title: &str) -> String {
    title.replace('`', "")
}

fn scope(o: &Opportunity) -> String {
    [
        o.project_name
            .clone()
            .unwrap_or("Multiple / unlinked projects".into()),
        format!("{} {}", fmt::number(o.frequency as f64), o.frequency_label),
        format!("{} affected", fmt::count(o.sessions_affected, "session")),
        fmt::count(o.project_coverage, "project"),
        format!(
            "Last observed {}",
            o.last_observed.as_deref().unwrap_or("unknown")
        ),
        classification(&o.classification),
    ]
    .join(" · ")
}

fn detail(t: &Theme, app: &App, o: &Opportunity) -> Vec<El> {
    let mut out = vec![
        workbench(
            t,
            o.project_id,
            o.evidence.iter().find_map(|e| e.session_id.clone()),
        ),
        fact(t, "Why it matters", &o.why_it_matters),
        fact(t, "What to try", &o.suggested_intervention),
        fact(t, "How to check", &o.verification_approach),
    ];
    if !o.projects_affected.is_empty() {
        out.push(fact(t, "Projects", &o.projects_affected.join(", ")));
    }
    if !o.limitations.is_empty() {
        out.push(limitations(t, &o.limitations));
    }
    out.push(widgets::heading(t, "Supporting evidence"));
    let seen: Vec<El> = o
        .evidence
        .iter()
        .filter_map(|e| {
            let id = e.session_id.as_deref()?;
            let about = format!(
                "{} · {}",
                e.source
                    .as_deref()
                    .map_or("—".into(), |s| source_label(app, s)),
                e.date.as_deref().unwrap_or("date unknown")
            );
            Some(session(
                t,
                id,
                &format!("Session {id}"),
                &about,
                e.note.as_deref(),
            ))
        })
        .collect();
    out.push(if seen.is_empty() {
        widgets::muted(t, "No direct session evidence references.")
    } else {
        col().w_full().gap(2.0).children(seen)
    });
    out
}
