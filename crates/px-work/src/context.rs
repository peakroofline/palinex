//! Context files: Palinex drafts them, you read the change, and only a
//! confirmed press writes a file.

use std::rc::Rc;

use px_ui::theme::{digits, size};
use px_ui::widgets::{self, Look};
use px_ui::{App, Theme, float, fmt};
use rune::{Color, El, GrowthSpec, ScrollSpec, TextStyle, Tx, col, el, row, text};
use rune_kit::Checkbox;
use serde::Deserialize;
use serde_json::json;

use crate::project::page;
use crate::state::{Project, Work, work};
use crate::words::{MONO, heading, link, plain, problem};

const TABS: [&str; 4] = ["Context", "Instructions", "Handoffs", "History"];
const FILES: [(&str, &str); 4] = [
    ("agents_md", "AGENTS.md"),
    ("repo_map", "REPO_MAP.md"),
    ("troubleshooting_md", "TROUBLESHOOTING.md"),
    ("handoff_md", "HANDOFF.md"),
];
const BUDGETS: [&str; 3] = ["compact", "standard", "detailed"];
const HISTORY: usize = 3;
const CODE: TextStyle = TextStyle::new(12.0, 450.0).lh(18.0).mono();

pub struct Context {
    project: Option<i64>,
    tab: usize,
    file: String,
    budget: usize,
    cloud: bool,
    split: bool,
    evidence: bool,
    detail: Option<Rc<Shown>>,
    /// The file in the history that loads now.
    opening: Option<i64>,
    detail_error: Option<(i64, String)>,
    busy: Option<Busy>,
    notice: Option<(String, bool)>,
    machine_local: String,
    ask: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Busy {
    Generate,
    Memory,
    Write,
}

impl Default for Context {
    fn default() -> Self {
        Self {
            project: None,
            tab: 0,
            file: "agents_md".into(),
            budget: 1,
            cloud: false,
            split: false,
            evidence: false,
            detail: None,
            opening: None,
            detail_error: None,
            busy: None,
            notice: None,
            machine_local: String::new(),
            ask: false,
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Analysis {
    counts: Counts,
    evidence: Evidence,
    recommendations: Vec<Advice>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Counts {
    sessions_scoped: i64,
    repeated_read_files: i64,
    repeated_read_events: i64,
    recurring_error_patterns: i64,
    recurring_error_events: i64,
    repeated_commands: i64,
    repeated_command_events: i64,
    human_corrections: i64,
    interrupted_sessions: i64,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Evidence {
    items: Vec<Item>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Item {
    evidence_id: String,
    kind: String,
    summary: String,
    count: i64,
    distinct_sessions: i64,
}
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct Advice {
    rank: i64,
    artifact_type: Option<String>,
    title: String,
    reason: String,
    recommended_token_budget: Option<String>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Artifact {
    id: i64,
    artifact_type: String,
    target_path: String,
    title: String,
    token_estimate: i64,
    status: String,
    created_at: String,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Detail {
    id: i64,
    project_id: i64,
    artifact_type: String,
    target_path: String,
    title: String,
    token_estimate: i64,
    status: String,
    previous_content: Option<String>,
    diff_text: Option<String>,
    evidence: Option<Evidence>,
    generation: Option<Generation>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Generation {
    mode: Option<String>,
    cache_hit: bool,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Cloud {
    fireworks_configured: bool,
    model: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Sign {
    Same,
    Add,
    Del,
    Hunk,
    Meta,
}

#[derive(Clone, Debug, PartialEq)]
struct Line {
    sign: Sign,
    text: String,
}

type Pair = (Option<Line>, Option<Line>);

/// One artifact with its change, cut into lines once.
struct Shown {
    a: Detail,
    lines: Vec<Line>,
    pairs: Vec<Pair>,
}

impl From<Detail> for Shown {
    fn from(a: Detail) -> Self {
        let lines = lines(a.diff_text.as_deref().unwrap_or(""));
        Self {
            pairs: pairs(&lines),
            lines,
            a,
        }
    }
}

fn lines(diff: &str) -> Vec<Line> {
    if diff.trim().is_empty() {
        return Vec::new();
    }
    // The two file names come before the first hunk. Later, `---` is content.
    let mut in_hunk = false;
    diff.trim_end_matches('\n')
        .split('\n')
        .map(|raw| {
            let (sign, text) = match raw.as_bytes().first() {
                Some(b'@') if raw.starts_with("@@") => {
                    in_hunk = true;
                    (Sign::Hunk, raw)
                }
                _ if !in_hunk => (Sign::Meta, raw),
                Some(b'+') => (Sign::Add, &raw[1..]),
                Some(b'-') => (Sign::Del, &raw[1..]),
                Some(b' ') => (Sign::Same, &raw[1..]),
                _ => (Sign::Same, raw),
            };
            Line {
                sign,
                text: text.into(),
            }
        })
        .collect()
}

/// Side by side: removed lines stand beside the added ones.
fn pairs(lines: &[Line]) -> Vec<Pair> {
    fn flush(out: &mut Vec<Pair>, dels: &mut Vec<Line>, adds: &mut Vec<Line>) {
        let count = dels.len().max(adds.len());
        let (mut d, mut a) = (dels.drain(..), adds.drain(..));
        out.extend((0..count).map(|_| (d.next(), a.next())));
    }
    let (mut out, mut dels, mut adds) = (Vec::new(), Vec::new(), Vec::new());
    for line in lines {
        match line.sign {
            Sign::Meta => {}
            Sign::Del => {
                if !adds.is_empty() {
                    flush(&mut out, &mut dels, &mut adds);
                }
                dels.push(line.clone())
            }
            Sign::Add => adds.push(line.clone()),
            Sign::Same | Sign::Hunk => {
                flush(&mut out, &mut dels, &mut adds);
                out.push((
                    Some(line.clone()),
                    (line.sign == Sign::Same).then(|| line.clone()),
                ));
            }
        }
    }
    flush(&mut out, &mut dels, &mut adds);
    out
}

fn tab_of(file: &str) -> usize {
    if file == "handoff_md" { 2 } else { 1 }
}

fn file_name(kind: &str) -> &str {
    match kind {
        "claude_md" => "CLAUDE.md",
        _ => FILES
            .iter()
            .find(|(k, _)| *k == kind)
            .map_or(kind, |(_, n)| n),
    }
}

fn state(app: &mut App) -> &mut Context {
    &mut work(app).context
}

fn history_path(id: i64) -> String {
    format!("/api/optimizer/artifacts?limit=50&project_id={id}")
}

fn reload(app: &App, id: i64) {
    app.api.refresh(&history_path(id));
    app.api.refresh(&format!("/api/optimizer/projects/{id}"));
}

fn pick_file(app: &mut App, file: &str) {
    let c = state(app);
    c.file = file.into();
    c.notice = None;
    if c.tab != HISTORY {
        c.tab = tab_of(file);
    }
}

fn generate(app: &mut App, id: i64) {
    let c = state(app);
    if c.busy.is_some() {
        return;
    }
    c.busy = Some(Busy::Generate);
    c.notice = None;
    let body = json!({ "project_id": id, "artifact_type": c.file, "token_budget": BUDGETS[c.budget], "dry_run": !c.cloud, "allow_cloud": c.cloud });
    app.api
        .post::<Detail>("/api/optimizer/generate", &body, move |app, _, answer| {
            reload(app, id);
            let c = state(app);
            c.busy = None;
            if c.project != Some(id) {
                return;
            }
            match answer {
                Ok(a) => {
                    let g = a.generation.as_ref();
                    let title = if a.title.is_empty() {
                        &a.target_path
                    } else {
                        &a.title
                    };
                    c.notice = Some((
                        format!(
                            "Generated {title} via {}{}.",
                            mode(g),
                            if g.is_some_and(|g| g.cache_hit) {
                                " (cache hit)"
                            } else {
                                ""
                            }
                        ),
                        false,
                    ));
                    c.tab = tab_of(&a.artifact_type);
                    c.detail = Some(Rc::new(a.into()));
                }
                Err(e) => c.notice = Some((format!("Generation failed: {}", e.message), true)),
            }
        });
}

fn mode(g: Option<&Generation>) -> String {
    g.and_then(|g| g.mode.clone())
        .unwrap_or_else(|| "generated".into())
        .replace('_', " ")
}

fn from_memory(app: &mut App, id: i64) {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct Proposed {
        persistent_project_markdown: String,
        machine_local_prerequisites: Option<String>,
    }
    let c = state(app);
    if c.busy.is_some() {
        return;
    }
    c.busy = Some(Busy::Memory);
    c.notice = None;
    c.machine_local.clear();
    let failed = |app: &mut App, id: i64, message: String| {
        let c = state(app);
        c.busy = None;
        if c.project == Some(id) {
            c.notice = Some((message, true));
        }
    };
    app.api.get::<Proposed>(format!("/api/projects/{id}/memory/proposed-instructions"), move |app, _, answer| {
        let p = match answer { Ok(p) => p, Err(e) => return failed(app, id, format!("Project memory draft failed: {}", e.message)) };
        if state(app).project == Some(id) { state(app).machine_local = p.machine_local_prerequisites.unwrap_or_default(); }
        if p.persistent_project_markdown.trim().is_empty() {
            return failed(app, id, "No confirmed project memory is available to draft shared instructions yet. Confirm memory records in the project Handoff tab first.".into());
        }
        app.api.post::<Detail>(format!("/api/projects/{id}/memory/draft-instructions"), &json!({}), move |app, _, answer| match answer {
            Err(e) => failed(app, id, format!("Project memory draft failed: {}", e.message)),
            Ok(a) => {
                reload(app, id);
                let c = state(app);
                c.busy = None;
                if c.project != Some(id) { return; }
                (c.file, c.tab) = ("agents_md".into(), 1);
                c.notice = Some(("Drafted AGENTS.md from confirmed project memory (offline). Review the diff before applying.".into(), false));
                c.detail = Some(Rc::new(a.into()));
            }
        });
    });
}

fn open_artifact(app: &mut App, artifact: i64) {
    let c = state(app);
    c.opening = Some(artifact);
    c.detail_error = None;
    app.api.get::<Detail>(
        format!("/api/optimizer/artifacts/{artifact}"),
        move |app, _, answer| {
            let c = state(app);
            if c.opening != Some(artifact) {
                return;
            }
            c.opening = None;
            match answer {
                Ok(a) => {
                    if c.project == Some(a.project_id) {
                        c.detail = Some(Rc::new(a.into()))
                    }
                }
                Err(e) => {
                    c.detail_error =
                        Some((artifact, format!("Could not load artifact: {}", e.message)))
                }
            }
        },
    );
}

/// Writes the file, or puts the old one back. Only the dialog calls it.
fn write(app: &mut App, _: &mut Tx) {
    let c = state(app);
    let Some(d) = c.detail.clone().filter(|_| c.busy.is_none()) else {
        return;
    };
    let apply = d.a.status != "applied";
    c.busy = Some(Busy::Write);
    c.notice = None;
    let (id, project) = (d.a.id, d.a.project_id);
    app.api.post::<Detail>(
        format!(
            "/api/optimizer/artifacts/{id}/{}",
            if apply { "apply" } else { "revert" }
        ),
        &json!({}),
        move |app, tx, answer| {
            reload(app, project);
            let c = state(app);
            c.busy = None;
            c.ask = false;
            let (message, bad) = match answer {
                Ok(a) => {
                    let message = if apply {
                        format!("Applied to {}.", a.target_path)
                    } else {
                        format!("Reverted {} to its previous content.", a.target_path)
                    };
                    if c.detail.as_ref().is_some_and(|d| d.a.id == id) {
                        c.detail = Some(Rc::new(a.into()));
                    }
                    (message, false)
                }
                Err(e) => (
                    format!(
                        "{} failed: {}",
                        if apply { "Apply" } else { "Revert" },
                        e.message
                    ),
                    true,
                ),
            };
            c.notice = (c.project == Some(project)).then(|| (message.clone(), bad));
            app.toast(message, bad, tx);
        },
    );
}

pub fn view(
    app: &App,
    t: &Rc<Theme>,
    w: &Work,
    id: i64,
    project: Option<&Project>,
    layer: &mut Vec<El>,
) -> El {
    let first = Context::default();
    let own = w.context.project == Some(id);
    if !own {
        app.api.mailbox.send(move |app, _| {
            let c = state(app);
            if c.project != Some(id) {
                *c = Context {
                    project: Some(id),
                    busy: c.busy,
                    ..Context::default()
                };
            }
        });
    }
    let c = if own { &w.context } else { &first };
    let path = format!("/api/optimizer/projects/{id}");
    let analysis = app.query::<Analysis>(&path);
    let cloud = app.query::<Cloud>("/api/semantic/status").data;
    let ready = cloud.as_ref().is_some_and(|s| {
        s.fireworks_configured
            && s.model
                .as_deref()
                .is_some_and(|m| !m.trim().is_empty() && m != "unconfigured")
    });
    let mut parts = vec![
        widgets::body(
            t,
            "Files such as AGENTS.md tell every new agent what it needs to know. Palinex drafts them from your history.",
        ),
        row().w_full().flex_wrap().gap(16.0).children(
            FILES.map(|(kind, name)| link(t, kind, name, move |app, _| pick_file(app, kind))),
        ),
        row().child(widgets::segmented(t, "parts", &TABS, c.tab, |app, n, _| {
            let c = state(app);
            c.tab = n;
            c.notice = None;
            if n != HISTORY {
                c.file = ["repo_map", "agents_md", "handoff_md"][n].into();
            }
        })),
    ];
    if let Some((words, bad)) = &c.notice {
        let ink = if *bad { t.bad } else { t.accent };
        parts.push(
            row()
                .key("notice")
                .w_full()
                .padding(12.0)
                .radius(10.0)
                .fill(ink.alpha(0.10))
                .border(1.0, ink.alpha(0.25))
                .child(
                    widgets::body(t, words.clone())
                        .color(t.text)
                        .grow(1.0)
                        .w(0.0),
                ),
        );
    }
    if cloud.is_some() && !ready {
        parts.push(widgets::muted(t, "Fireworks model is unconfigured (add a key in Settings for model-backed generation; deterministic local fallback remains available).").wrap().key("no cloud"));
    }
    let head = std::mem::take(&mut parts);
    match c.tab {
        0 => match (&analysis.data, &analysis.error) {
            (Some(a), _) => suggestions(t, c, a, &mut parts),
            (None, Some(e)) => parts.push(widgets::failed(t, e, path)),
            _ => parts.extend(
                [96.0, 124.0, 124.0]
                    .into_iter()
                    .enumerate()
                    .map(|(i, h)| widgets::card_loading(t, h).key(format!("loading {i}"))),
            ),
        },
        HISTORY => parts.push(history(app, t, c, id)),
        _ => {
            let count = analysis
                .data
                .as_ref()
                .map(|a| a.evidence.items.len() as i64);
            parts.push(maker(t, c, id, ready, count));
        }
    }
    if c.tab != 0 {
        if let Some((failed, e)) = &c.detail_error {
            let failed = *failed;
            parts.push(problem(t, "retry artifact", e, move |app, _| {
                open_artifact(app, failed)
            }));
        }
        match &c.detail {
            Some(d) => parts.push(detail(t, c, d)),
            None if c.opening.is_some() => parts.push(widgets::card_loading(t, 300.0)),
            None if c.tab != HISTORY => parts.push(widgets::empty(
                t,
                "No artifact loaded.",
                "Choose a token budget and select Generate to build a reviewable diff.",
                None,
            )),
            None => {}
        }
    }
    if let Some(d) = c.detail.as_ref().filter(|_| c.ask) {
        layer.extend(ask(t, d, project, c.busy == Some(Busy::Write)));
    }
    page(
        t,
        "context",
        head.into_iter()
            .chain([col().key(TABS[c.tab]).w_full().gap(16.0).children(parts)]),
    )
}

fn suggestions(t: &Theme, c: &Context, a: &Analysis, parts: &mut Vec<El>) {
    let n = &a.counts;
    let figure = |name: &str, value: String, note: Option<String>| {
        let f = col()
            .grow(1.0)
            .w(0.0)
            .min_w(140.0)
            .gap(3.0)
            .child(widgets::muted(t, name.to_string()))
            .child(text(value).font(digits(size::HEADING)).color(t.text));
        match note {
            Some(note) => f.child(widgets::muted(t, note)),
            None => f,
        }
    };
    let events = |n| Some(fmt::count(n, "event"));
    parts.push(
        row()
            .w_full()
            .flex_wrap()
            .items_start()
            .gap(18.0)
            .child(figure(
                "Sessions scoped",
                fmt::number(n.sessions_scoped as f64),
                None,
            ))
            .child(figure(
                "Repeated reads",
                fmt::count(n.repeated_read_files, "file"),
                events(n.repeated_read_events),
            ))
            .child(figure(
                "Recurring errors",
                fmt::count(n.recurring_error_patterns, "pattern"),
                events(n.recurring_error_events),
            ))
            .child(figure(
                "Setup commands",
                format!("{} repeated", fmt::number(n.repeated_commands as f64)),
                events(n.repeated_command_events),
            ))
            .child(figure(
                "Human corrections",
                fmt::number(n.human_corrections as f64),
                None,
            ))
            .child(figure(
                "Interrupted sessions",
                fmt::number(n.interrupted_sessions as f64),
                None,
            )),
    );
    parts.push(widgets::heading(t, "Suggested files"));
    if a.recommendations.is_empty() {
        parts.push(
            widgets::muted(
                t,
                "No recommendations yet. Index more sessions for this project to collect evidence.",
            )
            .wrap(),
        );
    }
    parts.extend(a.recommendations.iter().map(|r| {
        let advice = r.clone();
        widgets::card(t)
            .padding(14.0)
            .gap(9.0)
            .child(
                row()
                    .w_full()
                    .center_y()
                    .gap(9.0)
                    .child(widgets::pill(format!("#{}", r.rank), t.accent))
                    .child(widgets::strong(t, r.title.clone()).grow(1.0).w(0.0)),
            )
            .child(widgets::body(t, plain(&r.reason)))
            .child(row().child(widgets::button(
                t,
                &format!("draft {}", r.rank),
                "Draft this file",
                Look::Plain,
                move |app, _| {
                    let c = state(app);
                    if let Some(kind) = &advice.artifact_type {
                        c.file = kind.clone();
                    }
                    if let Some(b) = BUDGETS
                        .iter()
                        .position(|b| Some(*b) == advice.recommended_token_budget.as_deref())
                    {
                        c.budget = b;
                    }
                    c.tab = tab_of(&c.file);
                    c.notice = Some((
                        format!(
                            "Selected recommendation: {}. Review the budget and select Generate.",
                            advice.title
                        ),
                        false,
                    ));
                },
            )))
    }));
    let label = if c.evidence {
        "Hide the evidence behind these suggestions"
    } else {
        "The evidence behind these suggestions"
    };
    parts.push(link(t, "evidence", label, |app, _| {
        let c = state(app);
        c.evidence = !c.evidence;
    }));
    if c.evidence {
        parts.push(evidence(
            t,
            &a.evidence.items,
            "No evidence items were selected for this project.",
        ));
    }
}

fn evidence(t: &Theme, items: &[Item], none: &str) -> El {
    if items.is_empty() {
        return widgets::muted(t, none.to_string());
    }
    col().w_full().children(items.iter().map(|i| {
        row()
            .w_full()
            .gap(10.0)
            .py(8.0)
            .items_start()
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
            .child(
                text(i.evidence_id.clone())
                    .font(MONO)
                    .color(t.accent)
                    .w(34.0),
            )
            .child(
                col()
                    .grow(1.0)
                    .w(0.0)
                    .gap(3.0)
                    .child(widgets::body(t, plain(&i.summary)).wrap_anywhere())
                    .child(widgets::muted(
                        t,
                        format!(
                            "{} · {}× · {}",
                            i.kind.replace('_', " "),
                            fmt::number(i.count as f64),
                            fmt::count(i.distinct_sessions, "session")
                        ),
                    )),
            )
    }))
}

fn maker(t: &Theme, c: &Context, id: i64, ready: bool, evidence: Option<i64>) -> El {
    let busy = c.busy.is_some();
    let send = Checkbox::new(c.cloud && ready)
        .label("Send redacted evidence to cloud LLM (Fireworks)")
        .disabled(!ready)
        .on_toggle(|app: &mut App| {
            let c = state(app);
            c.cloud = !c.cloud;
        })
        .build(&t.kit);
    let mut from = format!("Generating {}", file_name(&c.file));
    if let Some(n) = evidence {
        from += &format!(" from {}", fmt::count(n, "evidence item"));
    }
    let mut card = widgets::card(t)
        .child(
            row()
                .w_full()
                .flex_wrap()
                .center_y()
                .gap(10.0)
                .child(widgets::muted(t, "Token budget"))
                .child(widgets::segmented(
                    t,
                    "token budget",
                    &["Compact ~500", "Standard ~1.5k", "Detailed ~4k"],
                    c.budget,
                    |app, n, _| state(app).budget = n,
                )),
        )
        .child(
            col().w_full().gap(4.0).child(send).child(
                widgets::muted(
                    t,
                    if ready {
                        "Off = 100% local offline generation"
                    } else {
                        "Fireworks is not configured, so cloud generation is unavailable."
                    },
                )
                .wrap(),
            ),
        )
        .child(widgets::muted(t, from))
        .child(
            row()
                .w_full()
                .flex_wrap()
                .gap(8.0)
                .child(
                    widgets::button(
                        t,
                        "generate",
                        if c.busy == Some(Busy::Generate) {
                            "Generating…"
                        } else {
                            "Generate"
                        },
                        Look::Main,
                        move |app, _| generate(app, id),
                    )
                    .disabled(busy),
                )
                .child(
                    widgets::button(
                        t,
                        "from memory",
                        if c.busy == Some(Busy::Memory) {
                            "Drafting…"
                        } else {
                            "Draft from Project Memory (Offline)"
                        },
                        Look::Plain,
                        move |app, _| from_memory(app, id),
                    )
                    .disabled(busy),
                ),
        );
    if !c.machine_local.is_empty() {
        card = card.child(
            row()
                .w_full()
                .gap(8.0)
                .items_start()
                .child(widgets::pill("machine-local (not shared)", t.warn))
                .child(widgets::body(t, c.machine_local.clone()).grow(1.0).w(0.0)),
        );
    }
    card
}

fn status_color(t: &Theme, status: &str) -> Color {
    match status {
        "applied" => t.good,
        "draft" => t.warn,
        "reverted" => t.text_2,
        _ => t.muted,
    }
}

fn history(app: &App, t: &Theme, c: &Context, id: i64) -> El {
    let path = history_path(id);
    let answer = app.query::<Vec<Artifact>>(&path);
    let card = widgets::section(t, "Artifact history", None);
    match (&answer.data, &answer.error) {
        (None, Some(e)) => card.child(widgets::failed(t, e, path)),
        (None, None) => card
            .child(widgets::skeleton(t, 380.0, 13.0))
            .child(widgets::skeleton(t, 340.0, 13.0)),
        (Some(all), _) if all.is_empty() => card.child(widgets::muted(
            t,
            "No generated artifacts for this project yet.",
        )),
        (Some(all), _) => {
            // The newest opens on its own, as there is nothing else to see here.
            if c.project == Some(id)
                && c.detail.is_none()
                && c.opening.is_none()
                && c.detail_error.is_none()
            {
                let newest = all[0].id;
                app.api.mailbox.send(move |app, _| {
                    if state(app).detail.is_none() && state(app).opening.is_none() {
                        open_artifact(app, newest)
                    }
                });
            }
            card.child(col().w_full().gap(2.0).children(all.iter().map(|a| {
                let (artifact, on) = (a.id, c.detail.as_ref().is_some_and(|d| d.a.id == a.id));
                row()
                    .key(format!("artifact {artifact}"))
                    .role("button")
                    .label(a.title.clone())
                    .focusable(true)
                    .w_full()
                    .h(38.0)
                    .px(10.0)
                    .gap(12.0)
                    .center_y()
                    .radius(9.0)
                    .fill(if on { t.selected } else { Color::TRANSPARENT })
                    .hover(t.text.alpha(0.05))
                    .on_press(move |app: &mut App| open_artifact(app, artifact))
                    .child(
                        widgets::strong(t, heading(&a.title))
                            .truncate()
                            .grow(1.0)
                            .w(0.0),
                    )
                    .child(
                        widgets::muted(t, file_name(&a.artifact_type).to_string())
                            .help(a.target_path.clone()),
                    )
                    .child(widgets::pill(a.status.clone(), status_color(t, &a.status)))
                    .child(
                        row().w(64.0).justify_end().child(
                            text(fmt::number(a.token_estimate as f64))
                                .font(digits(size::SMALL))
                                .color(t.text_2)
                                .help("Tokens"),
                        ),
                    )
                    .child(
                        row().w(100.0).justify_end().child(
                            text(fmt::short_date(&a.created_at))
                                .font(digits(size::SMALL))
                                .color(t.muted),
                        ),
                    )
            })))
        }
    }
}

fn detail(t: &Rc<Theme>, c: &Context, d: &Rc<Shown>) -> El {
    let a = &d.a;
    let cache = if a.generation.as_ref().is_some_and(|g| g.cache_hit) {
        " (cache hit)"
    } else {
        ""
    };
    let facts = format!(
        "{} · ~{} tokens · {}{cache}",
        a.target_path,
        fmt::number(a.token_estimate as f64),
        mode(a.generation.as_ref())
    );
    let busy = c.busy.is_some();
    let act = match a.status.as_str() {
        "draft" | "reverted" => Some(("Apply…", Look::Plain)),
        "applied" => Some(("Revert…", Look::Danger)),
        _ => None,
    };
    let mut head = row().w_full().center_y().gap(10.0).child(
        col()
            .grow(1.0)
            .w(0.0)
            .gap(4.0)
            .child(
                row()
                    .gap(9.0)
                    .center_y()
                    .child(widgets::heading(t, heading(&a.title)))
                    .child(widgets::pill(a.status.clone(), status_color(t, &a.status))),
            )
            .child(widgets::muted(t, facts).wrap()),
    );
    if let Some((label, look)) = act {
        head = head.child(
            widgets::button(t, "write", label, look, |app, _| state(app).ask = true).disabled(busy),
        );
    }
    let card = widgets::card(t)
        .key(format!("artifact {}", a.id))
        .child(head);
    if d.lines.is_empty() {
        return card.child(widgets::muted(t, "No diff recorded for this artifact."));
    }
    let sides = row()
        .w_full()
        .center_y()
        .gap(12.0)
        .child(widgets::segmented(
            t,
            "sides",
            &["Unified", "Side by side"],
            usize::from(c.split),
            |app, n, _| state(app).split = n == 1,
        ))
        .child(widgets::muted(
            t,
            fmt::count(d.lines.len() as i64, "diff line"),
        ));
    card.child(sides)
        .child(diff(t, d, c.split))
        .child(widgets::strong(t, "Evidence citations"))
        .child(evidence(
            t,
            a.evidence.as_ref().map_or(&[], |e| &e.items),
            "No evidence citations were attached to this artifact.",
        ))
}

fn diff(t: &Rc<Theme>, d: &Rc<Shown>, split: bool) -> El {
    let count = if split { d.pairs.len() } else { d.lines.len() };
    let (t2, d2) = (t.clone(), d.clone());
    let cell = move |t: &Theme, line: Option<&Line>| {
        let Some(line) = line else {
            return row().fill(t.text.alpha(0.03));
        };
        let (sign, fill, ink) = match line.sign {
            Sign::Add => ("+", t.good.alpha(0.14), t.text),
            Sign::Del => ("-", t.bad.alpha(0.14), t.text),
            Sign::Hunk => ("@", t.accent.alpha(0.08), t.muted),
            Sign::Meta => (" ", Color::TRANSPARENT, t.muted),
            Sign::Same => (" ", Color::TRANSPARENT, t.text_2),
        };
        let words = if line.text.is_empty() {
            " "
        } else {
            &line.text
        };
        row()
            .px(10.0)
            .fill(fill)
            .child(text(sign).font(CODE).color(t.muted).w(16.0))
            .child(
                text(words)
                    .font(CODE)
                    .color(ink)
                    .wrap_anywhere()
                    .selectable(true)
                    .grow(1.0)
                    .w(0.0),
            )
    };
    let rows = col()
        .key(if split { "split" } else { "unified" })
        .w_full()
        .growth(GrowthSpec::default())
        .selection_group(true)
        .virtual_rows(
            count,
            18.0,
            |_: &App, i| i.to_string().into(),
            move |_: &App, i| {
                if !split {
                    return cell(&t2, d2.lines.get(i)).w_full();
                }
                let Some((left, right)) = d2.pairs.get(i) else {
                    return el();
                };
                if left.as_ref().is_some_and(|l| l.sign == Sign::Hunk) {
                    return cell(&t2, left.as_ref()).w_full();
                }
                row()
                    .w_full()
                    .items_stretch()
                    .gap(1.0)
                    .child(cell(&t2, left.as_ref()).grow(1.0).w(0.0))
                    .child(cell(&t2, right.as_ref()).grow(1.0).w(0.0))
            },
        );
    col()
        .w_full()
        .radius(10.0)
        .border(1.0, t.border)
        .fill(t.bg)
        .clip_rounded(10.0)
        .child(
            col()
                .key("diff")
                .w_full()
                .h((count as f32 * 18.0 + 40.0).clamp(80.0, 440.0))
                .scroll(ScrollSpec::default())
                .child(rows),
        )
}

fn ask(t: &Theme, d: &Shown, project: Option<&Project>, busy: bool) -> Vec<El> {
    let a = &d.a;
    let apply = a.status != "applied";
    let file = match project.and_then(|p| p.root_path.as_deref()) {
        Some(root) => format!("{}/{}", root.trim_end_matches(['/', '\\']), a.target_path),
        None => a.target_path.clone(),
    };
    let new = a.previous_content.is_none();
    let (title, what, label) = match (apply, new) {
        (true, true) => (
            "Create this file?",
            "This creates a file in your project folder. You can revert it later.",
            "Create file",
        ),
        (true, false) => (
            "Change this file?",
            "This replaces the content of a file in your project folder. Palinex keeps the old content, so you can revert it.",
            "Change file",
        ),
        (false, true) => (
            "Delete this file again?",
            "The file did not exist before, so this deletes it from your project folder.",
            "Delete file",
        ),
        (false, false) => (
            "Restore the old file?",
            "This puts the previous content back in your project folder.",
            "Restore file",
        ),
    };
    let body = vec![
        widgets::body(t, what),
        text(file)
            .font(MONO)
            .color(t.text)
            .wrap_anywhere()
            .selectable(true),
        widgets::muted(
            t,
            "If the file changed since then, Palinex stops and changes nothing.",
        )
        .wrap(),
    ];
    let close = |app: &mut App, _: &mut Tx| {
        let c = state(app);
        if c.busy != Some(Busy::Write) {
            c.ask = false;
        }
    };
    float::confirm(
        t,
        "write file",
        title,
        body,
        (
            if busy { "Working…" } else { label },
            if apply { Look::Main } else { Look::Danger },
        ),
        busy,
        write,
        close,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_diff_stands_side_by_side() {
        let all =
            lines("--- a/A.md\n+++ b/A.md\n@@ -1,3 +1,3 @@\n same\n-old\n-gone\n+new\n---- rule\n");
        assert_eq!(
            all.iter().map(|l| l.sign).collect::<Vec<_>>(),
            [
                Sign::Meta,
                Sign::Meta,
                Sign::Hunk,
                Sign::Same,
                Sign::Del,
                Sign::Del,
                Sign::Add,
                Sign::Del
            ]
        );
        let rows = pairs(&all);
        let words = |p: &Pair| {
            (
                p.0.as_ref().map(|l| l.text.clone()),
                p.1.as_ref().map(|l| l.text.clone()),
            )
        };
        let some = |s: &str| Some(s.to_string());
        assert_eq!(
            rows.iter().skip(1).map(words).collect::<Vec<_>>(),
            [
                (some("same"), some("same")),
                (some("old"), some("new")),
                (some("gone"), None),
                (some("--- rule"), None)
            ]
        );
        assert!(lines(" \n").is_empty());
    }
}
