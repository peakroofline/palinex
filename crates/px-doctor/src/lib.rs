//! Doctor: what keeps going wrong and how to fix it, with the patterns and
//! opportunities behind it.

mod fixes;
mod opportunities;
mod patterns;

use px_ui::api::params;
use px_ui::route::{DoctorTab, SessionJump, WorkFilter, WorkTab};
use px_ui::theme::size;
use px_ui::widgets;
use px_ui::{App, Route, Screen, Theme, float};
use rune::{Color, Cx, El, Tx, row, text};
use serde::Deserialize;

pub use fixes::FixesState;
pub use opportunities::OpportunitiesState;
pub use patterns::PatternsState;

pub fn view(app: &App, cx: &mut Cx<App>) -> Screen {
    let t = &*Theme::of(app, cx);
    let tab = match app.route {
        Route::Doctor(tab) => tab,
        _ => DoctorTab::Fixes,
    };
    let tabs = widgets::segmented(
        t,
        "doctor tabs",
        &["Fixes", "Patterns", "Opportunities"],
        tab as usize,
        |app, i, _| {
            app.go(Route::Doctor(
                [
                    DoctorTab::Fixes,
                    DoctorTab::Insights,
                    DoctorTab::Opportunities,
                ][i],
            ));
        },
    );
    let mut layer = Vec::new();
    let mut page = vec![row().w_full().child(tabs)];
    match tab {
        DoctorTab::Fixes => fixes::view(t, app, &mut page, &mut layer),
        DoctorTab::Insights => patterns::view(t, app, &mut page, &mut layer),
        DoctorTab::Opportunities => opportunities::view(t, app, &mut page, &mut layer),
    }
    // A key per tab: each one arrives and scrolls on its own.
    Screen {
        body: widgets::page(
            t,
            ["doctor fixes", "doctor patterns", "doctor opportunities"][tab as usize],
            page,
        ),
        layer,
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub(crate) struct Project {
    pub id: i64,
    pub name: String,
    pub last_active: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Source {
    name: String,
    display_name: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Scan {
    scanning: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Status {
    sources: Vec<Source>,
    background_scan: Option<Scan>,
}

pub(crate) fn projects(app: &App) -> Vec<(String, String)> {
    let known = app.query::<Vec<Project>>("/api/projects").data;
    std::iter::once((String::new(), "All projects".into()))
        .chain(
            known
                .iter()
                .flat_map(|p| p.iter())
                .map(|p| (p.id.to_string(), p.name.clone())),
        )
        .collect()
}

pub(crate) fn sources(app: &App) -> Vec<(String, String)> {
    let known = app.query::<Status>("/api/status").data;
    std::iter::once((String::new(), "All sources".into()))
        .chain(known.iter().flat_map(|s| s.sources.iter()).map(|s| {
            (
                s.name.clone(),
                if s.display_name.is_empty() {
                    &s.name
                } else {
                    &s.display_name
                }
                .clone(),
            )
        }))
        .collect()
}

pub(crate) fn source_label(app: &App, name: &str) -> String {
    sources(app)
        .into_iter()
        .find(|s| s.0 == name)
        .map_or_else(|| name.to_string(), |s| s.1)
}

pub(crate) fn scanning(app: &App) -> bool {
    app.query::<Status>("/api/status")
        .data
        .is_some_and(|s| s.background_scan.as_ref().is_some_and(|s| s.scanning))
}

/// The filters of Patterns and Opportunities.
#[derive(Default)]
pub struct Filter {
    pub project: Option<i64>,
    pub source: String,
    open: Option<bool>,
}

impl Filter {
    fn params(&self, app: &App, category: Option<&str>) -> String {
        let more = params(&[
            ("category", category.map(Into::into)),
            ("project_id", self.project.map(|id| id.to_string())),
            (
                "source",
                (!self.source.is_empty()).then(|| self.source.clone()),
            ),
        ]);
        let range = app.prefs.range_params();
        if more.is_empty() {
            range
        } else {
            format!("{range}&{more}")
        }
    }
}

/// The period, the project and the source. `of` finds the filter in the state.
pub(crate) fn filters(
    t: &Theme,
    app: &App,
    f: &Filter,
    of: fn(&mut App) -> &mut Filter,
    layer: &mut Vec<El>,
) -> El {
    let project = f.project.map_or(String::new(), |id| id.to_string());
    row()
        .w_full()
        .flex_wrap()
        .gaps(8.0, 10.0)
        .center_y()
        .child(widgets::range_picker(t, app))
        .child(
            float::select(
                t,
                "filter project",
                "Project",
                &projects(app),
                &project,
                f.open == Some(true),
                move |app, open| of(app).open = open.then_some(true),
                move |app, id, _| of(app).project = id.parse().ok(),
                layer,
            )
            .w(172.0),
        )
        .child(
            float::select(
                t,
                "filter source",
                "Source",
                &sources(app),
                &f.source,
                f.open == Some(false),
                move |app, open| of(app).open = open.then_some(false),
                move |app, id, _| of(app).source = id.into(),
                layer,
            )
            .w(172.0),
        )
}

pub(crate) fn go_context(app: &mut App, project: Option<i64>) {
    app.go(Route::Work {
        project,
        tab: WorkTab::Context,
    });
}

pub(crate) fn go_session(app: &mut App, id: &str, seq: Option<i64>) {
    app.slot_mut::<SessionJump>().0 = seq;
    app.go(Route::Session(id.into()));
}

/// Where a finding points: a session, a project, a source or a model.
#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub(crate) struct Reference {
    pub session_id: Option<String>,
    pub project_id: Option<i64>,
    pub source: Option<String>,
    pub model: Option<String>,
    pub seq: Option<i64>,
    pub note: Option<String>,
}

impl Reference {
    pub fn label(&self, app: &App) -> String {
        let name = if let Some(id) = &self.session_id {
            format!("Session {id}")
        } else if let Some(id) = self.project_id {
            format!(
                "Project {}",
                projects(app)
                    .into_iter()
                    .find(|p| p.0 == id.to_string())
                    .map_or(format!("#{id}"), |p| p.1)
            )
        } else if let Some(source) = &self.source {
            format!("Source {}", source_label(app, source))
        } else if let Some(model) = &self.model {
            format!("Model {model}")
        } else {
            String::new()
        };
        match &self.note {
            Some(note) if !note.is_empty() => format!("{name} — {note}"),
            _ => name,
        }
    }

    pub fn open(&self, app: &mut App) {
        if let Some(id) = &self.session_id {
            go_session(app, id, self.seq);
        } else if self.project_id.is_some() || self.source.is_some() {
            app.go_work(WorkFilter {
                project: self.project_id,
                agent: self.source.clone(),
                ..WorkFilter::default()
            });
        } else if self.model.is_some() {
            app.go(Route::Trends);
        }
    }
}

pub(crate) fn link(
    t: &Theme,
    key: impl Into<String>,
    label: &str,
    press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    row()
        .key(key.into())
        .role("button")
        .label(label)
        .focusable(true)
        .px(4.0)
        .radius(5.0)
        .hover(t.accent_soft)
        .on_press(press)
        .child(text(label).font(size::BODY).color(t.accent))
}

pub(crate) fn caption(s: &str, ink: Color) -> El {
    text(s).font(size::CAPTION).color(ink)
}

/// A name above a paragraph.
pub(crate) fn fact(t: &Theme, name: &str, value: &str) -> El {
    rune::col()
        .w_full()
        .gap(3.0)
        .child(widgets::muted(t, name))
        .child(text(value).font(size::BODY).color(t.text).wrap().w_full())
}
