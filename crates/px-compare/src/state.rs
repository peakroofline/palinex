//! What the four tabs remember, and everything that changes something:
//! starting and stopping runs, making task sets, checking environments.
//! Nothing here runs without a press.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use chrono::{Datelike, Days, NaiveDate, Utc};
use px_ui::data::Status;
use px_ui::route::{CompareTab, NewTask, ReplayProject};
use px_ui::{ApiError, App, Route, fmt};
use rune::{FileDialogOptions, TextEdit, Tx};
use rune_kit::NumberFieldState;
use serde_json::{Value, json};

use crate::data::*;
use crate::logic::{self, Choice, Edited, Press, Settings, Tasks};

/// The saved answer to "Run code on this computer?".
const ALLOW: &str = "allow_local_exec";

/// A line that tells how something ended.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notice {
    pub text: String,
    pub bad: bool,
}

impl Notice {
    pub fn good(text: impl Into<String>) -> Option<Self> {
        Some(Self {
            text: text.into(),
            bad: false,
        })
    }
    pub fn bad(text: impl Into<String>) -> Option<Self> {
        Some(Self {
            text: text.into(),
            bad: true,
        })
    }
}

/// What waits for the answer to "Run code on this computer?".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Then {
    Test,
    Validate(i64),
}

/// The list that is open now. One at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    ContextFile,
    EarlierTests,
    TaskSet,
    EnvStatus,
    EnvContext,
    Session,
}

#[derive(Default)]
pub struct Compare {
    pub run: RunState,
    pub results: ResultsState,
    pub sets: SetsState,
    pub replay: ReplayState,
    pub ask: Option<Then>,
    pub list: Option<List>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Step {
    #[default]
    Idle,
    Preparing,
    Starting,
}

pub struct RunState {
    /// Test a context file, instead of comparing models.
    pub context: bool,
    pub tasks: Tasks,
    pub all_sets: bool,
    /// `None` until the user picks: then the first choice is made for them.
    pub models: Option<Vec<String>>,
    pub added: Vec<String>,
    pub picking: bool,
    pub search: TextEdit,
    pub key: TextEdit,
    pub key_busy: bool,
    pub key_error: String,
    pub artifact: Option<i64>,
    pub attempts: NumberFieldState,
    pub limit: NumberFieldState,
    pub longest: NumberFieldState,
    pub at_once: NumberFieldState,
    pub turns: NumberFieldState,
    pub agentic: bool,
    pub drafts: bool,
    pub advanced: bool,
    pub step: Step,
    pub error: String,
    pub stopping: bool,
    /// The run whose result shows. `None`: the newest that compares something.
    pub open: Option<i64>,
    pub open_ab: Option<i64>,
    pub each_task: bool,
    /// The cell whose answers are in the drawer: task and model.
    pub cell: Option<(i64, String)>,
    /// The path that is asked again every second.
    pub watching: Option<String>,
    /// A run made by hand, for pictures and tests. Nothing is asked for it.
    pub by_hand: Option<Rc<RunDetail>>,
}

impl Default for RunState {
    fn default() -> Self {
        let number = |n| NumberFieldState::new(Some(n));
        Self {
            context: false,
            tasks: Tasks::Python,
            all_sets: false,
            models: None,
            added: Vec::new(),
            picking: false,
            search: TextEdit::default(),
            key: TextEdit::default(),
            key_busy: false,
            key_error: String::new(),
            artifact: None,
            attempts: number(1.0),
            limit: number(2.0),
            longest: number(24576.0),
            at_once: number(8.0),
            turns: number(8.0),
            agentic: false,
            drafts: false,
            advanced: false,
            step: Step::Idle,
            error: String::new(),
            stopping: false,
            open: None,
            open_ab: None,
            each_task: false,
            cell: None,
            watching: None,
            by_hand: None,
        }
    }
}

#[derive(Default)]
pub struct ResultsState {
    pub past_runs: bool,
    /// `None`: the set of the run to show. `Some(None)`: all sets.
    pub set: Option<Option<i64>>,
    pub objective: usize,
    pub exploratory: bool,
    pub caveat_open: bool,
    pub method_open: bool,
    pub advisor_open: bool,
    pub advisor: AdvisorState,
}

pub struct AdvisorState {
    pub tasks: usize,
    pub agentic: bool,
    pub objective: usize,
    pub busy: bool,
    pub notice: Option<Notice>,
}

impl Default for AdvisorState {
    fn default() -> Self {
        Self {
            tasks: 2,
            agentic: false,
            objective: 0,
            busy: false,
            notice: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Job {
    Validate,
    Audit,
    Save,
    Create,
}

/// The fields of one task while it is edited.
#[derive(Default)]
pub struct TaskFields {
    pub title: TextEdit,
    pub category: TextEdit,
    pub difficulty: TextEdit,
    pub prompt: TextEdit,
    pub constraints: TextEdit,
}

#[derive(Default)]
pub struct SetsState {
    pub open: Option<i64>,
    pub filter: usize,
    pub more: bool,
    /// The task whose whole text shows.
    pub read: Option<i64>,
    pub edits: Option<HashMap<i64, TaskFields>>,
    pub busy: Option<Job>,
    pub notice: Option<Notice>,
    /// The form that makes a set. `None`: the list.
    pub creating: Option<usize>,
    pub form: Form,
}

pub struct Form {
    pub notice: Option<Notice>,
    pub python_name: TextEdit,
    pub suite: usize,
    pub size: usize,
    pub seed: TextEdit,
    pub vary: bool,
    pub name: TextEdit,
    pub count: NumberFieldState,
    pub difficulty: TextEdit,
    pub language: TextEdit,
    pub category: TextEdit,
    pub description: TextEdit,
    pub session: TextEdit,
    pub session_name: TextEdit,
    pub session_language: TextEdit,
    pub format: usize,
    pub text: TextEdit,
}

impl Default for Form {
    fn default() -> Self {
        Self {
            notice: None,
            python_name: TextEdit::default(),
            suite: 0,
            size: 1,
            seed: TextEdit::default(),
            vary: false,
            name: TextEdit::default(),
            count: NumberFieldState::new(Some(3.0)),
            difficulty: TextEdit::default(),
            language: TextEdit::default(),
            category: TextEdit::default(),
            description: TextEdit::default(),
            session: TextEdit::default(),
            session_name: TextEdit::default(),
            session_language: TextEdit::default(),
            format: 0,
            text: TextEdit::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    Discover,
    Mine,
    Verify,
    Compile,
    Save,
    Preflight,
    Export,
}

#[derive(Default)]
pub struct ReplayState {
    pub project: Option<i64>,
    pub status: usize,
    pub all: bool,
    pub where_open: bool,
    pub busy: Option<Work>,
    pub notice: Option<Notice>,
    pub open: Option<i64>,
    pub panel: Panel,
}

/// The drawer of one environment. It starts empty for each one.
#[derive(Default)]
pub struct Panel {
    /// The fields hold what the environment holds.
    pub filled: bool,
    pub base: TextEdit,
    pub verify: TextEdit,
    pub guided: bool,
    /// "Confirm isolated temporary worktree execution".
    pub confirmed: bool,
    pub patches: bool,
    pub notice: Option<Notice>,
    pub mined: Option<Rc<Mined>>,
    pub proof: Option<Rc<Proof>>,
    /// Id, number of tasks and state of the new task set.
    pub compiled: Option<(i64, i64, String)>,
    pub checked: Option<Rc<Preflight>>,
    pub manifest: Option<Rc<str>>,
}

pub fn of(app: &mut App) -> &mut Compare {
    app.slot_mut()
}

/// Compare opens: take what another page left for it.
pub fn arrive(app: &mut App) {
    if app.slot::<NewTask>().is_some_and(|n| n.0.is_some()) {
        let session = app.slot_mut::<NewTask>().0.take().unwrap_or_default();
        let sets = &mut of(app).sets;
        sets.creating = Some(SESSION);
        sets.form.notice = None;
        sets.form.session = TextEdit::new(session);
    }
    if app.slot::<ReplayProject>().is_some_and(|p| p.0.is_some()) {
        let project = app.slot_mut::<ReplayProject>().0.take();
        of(app).replay.project = project;
    }
}

/// The place of these forms in `sets::FORMS`.
pub const DESCRIPTION: usize = 2;
pub const SESSION: usize = 3;

/// Shows one run on the Run tab.
pub fn open_run(app: &mut App, id: i64) {
    let run = &mut of(app).run;
    run.context = false;
    run.open = Some(id);
    run.cell = None;
}

/// Shows an answer of `/api/arena/runs/{id}` that was made by hand. Nothing is
/// started or asked again: this is for pictures and tests.
pub fn show_run(app: &mut App, answer: Value) {
    of(app).run.by_hand = serde_json::from_value(answer).ok().map(Rc::new);
}

// ---- What the Run tab knows ----

/// Everything that the choice of tasks and models depends on.
pub struct Facts {
    pub benches: Option<Rc<Vec<Bench>>>,
    pub harnesses: Rc<Vec<Harness>>,
    /// Why no agent is in the list, when the question itself failed.
    pub harnesses_error: Option<ApiError>,
    pub looking: bool,
    pub providers: Option<Rc<Providers>>,
    pub pool: Vec<Choice>,
    pub picked: Vec<String>,
    pub scanning: bool,
}

impl Facts {
    pub fn of(app: &App, run: &RunState) -> Self {
        // Most agents are there at once. Some need seconds to list their models.
        let quick = app.query::<Vec<Harness>>("/api/arena/harnesses?quick=true");
        let full = (!quick.first_load()).then(|| app.query::<Vec<Harness>>("/api/arena/harnesses"));
        let looking = full.as_ref().is_none_or(|f| f.first_load());
        let (found, full_error) = full.map_or((None, None), |f| (f.data, f.error));
        // The full list counts more than the quick one, also when it is empty.
        let error = match (&found, looking) {
            (None, false) => full_error.or(quick.error),
            _ => None,
        };
        let harnesses = found.or(quick.data).unwrap_or_default();
        let harnesses_error = error.filter(|_| harnesses.is_empty());
        let semantic = app.query::<Semantic>("/api/semantic/status").data;
        let answer = app.query::<Providers>("/api/arena/providers");
        let providers = answer.data.or_else(|| {
            answer.error.map(|_| {
                Rc::new(Providers {
                    fireworks_configured: semantic.as_ref().is_some_and(|s| s.fireworks_configured),
                    ..Providers::default()
                })
            })
        });
        let none = Providers::default();
        let configured = semantic.as_ref().map_or("", |s| &*s.model);
        let pool = logic::model_pool(
            &harnesses,
            providers.as_deref().unwrap_or(&none),
            &run.added,
            configured,
        );
        let wanted = run
            .models
            .clone()
            .unwrap_or_else(|| logic::first_models(&harnesses, &pool));
        let picked = pool
            .iter()
            .filter(|c| wanted.contains(&c.id))
            .map(|c| c.id.clone())
            .collect();
        let scanning = app
            .query::<Status>("/api/status")
            .data
            .is_some_and(|s| s.scanning());
        Self {
            benches: app.query("/api/benchmarks").data,
            harnesses,
            harnesses_error,
            looking,
            providers,
            pool,
            picked,
            scanning,
        }
    }

    pub fn fireworks(&self) -> bool {
        self.providers
            .as_ref()
            .is_some_and(|p| p.fireworks_configured)
    }

    pub fn any_provider(&self) -> bool {
        !self.harnesses.is_empty()
            || self
                .providers
                .as_ref()
                .is_some_and(|p| p.fireworks_configured || p.openrouter_configured)
    }

    pub fn benches(&self) -> &[Bench] {
        self.benches.as_ref().map_or(&[], |b| b.as_slice())
    }
}

pub fn bench_path(id: i64) -> String {
    format!("/api/benchmarks/{id}")
}
pub fn run_path(id: i64) -> String {
    format!("/api/arena/runs/{id}")
}
pub fn ab_path(id: i64) -> String {
    format!("/api/arena/ab-runs/{id}")
}

pub fn allowed(app: &App) -> bool {
    app.prefs
        .other
        .get(ALLOW)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

pub fn set_allowed(app: &mut App, on: bool) {
    app.set_prefs(|p| {
        p.other.insert(ALLOW.into(), json!(on));
    });
}

/// The result that shows: the open run, or the newest that compares something.
pub fn shown_run(app: &App, run: &RunState) -> Option<i64> {
    run.open.or_else(|| {
        logic::run_to_show(&app.query::<Vec<RunRow>>("/api/arena/runs").data?).map(|r| r.id)
    })
}

/// The run of models that is going on now, if the page shows one.
pub fn running_run(app: &App, run: &RunState) -> Option<i64> {
    if let Some(run) = &run.by_hand {
        return run.is_running().then_some(run.run.id);
    }
    let id = shown_run(app, run)?;
    app.query::<RunDetail>(&run_path(id))
        .data
        .is_some_and(|d| d.is_running())
        .then_some(id)
}

pub fn shown_ab(app: &App, run: &RunState) -> Option<i64> {
    run.open_ab.or_else(|| {
        app.query::<Vec<AbRow>>("/api/arena/ab-runs")
            .data?
            .first()
            .map(|r| r.id)
    })
}

pub fn is_busy(app: &App, run: &RunState) -> bool {
    let ab = || {
        run.context
            && shown_ab(app, run).is_some_and(|id| {
                app.query::<AbDetail>(&ab_path(id))
                    .data
                    .is_some_and(|d| logic::is_running(&d.status))
            })
    };
    run.step != Step::Idle || running_run(app, run).is_some() || ab()
}

pub fn artifacts(app: &App) -> Rc<Vec<Artifact>> {
    app.query("/api/optimizer/artifacts?limit=50")
        .data
        .unwrap_or_default()
}

pub fn needs_exec(app: &App, run: &RunState, facts: &Facts) -> bool {
    let detail = if let Tasks::Set(id) = run.tasks {
        app.query::<BenchDetail>(&bench_path(id)).data
    } else {
        None
    };
    logic::needs_local_exec(run.tasks, &facts.picked, detail.as_deref(), facts.benches())
}

// ---- Run a test ----

/// Reads the state of the page outside a view.
fn read<R>(app: &App, f: impl FnOnce(&Compare) -> R) -> R {
    match app.slot::<Compare>() {
        Some(state) => f(state),
        None => f(&Compare::default()),
    }
}

pub fn toggle_model(app: &mut App, id: &str) {
    let mut models = read(app, |s| Facts::of(app, &s.run)).picked;
    if let Some(at) = models.iter().position(|m| m == id) {
        models.remove(at);
    } else {
        models.push(id.into());
    }
    of(app).run.models = Some(models);
}

/// Enter in the search field of the picker.
pub fn add_typed_model(app: &mut App) {
    let typed = read(app, |s| s.run.search.text.trim().to_string());
    if typed.is_empty() {
        return;
    }
    let facts = read(app, |s| Facts::of(app, &s.run));
    let answer = logic::models_to_add(&typed, &facts.pool, facts.fireworks());
    let run = &mut of(app).run;
    run.error.clear();
    match answer {
        Ok(None) => {}
        Err(why) => run.error = why.into(),
        Ok(Some(ids)) => {
            let mut models = facts.picked;
            for id in ids {
                if !run.added.contains(&id) {
                    run.added.push(id.clone());
                }
                if !models.contains(&id) {
                    models.push(id);
                }
            }
            run.models = Some(models);
            run.search = TextEdit::default();
        }
    }
}

/// Check first, so that a wrong key is never saved.
pub fn connect_fireworks(app: &mut App) {
    let key = read(app, |s| s.run.key.text.trim().to_string());
    if key.is_empty() || read(app, |s| s.run.key_busy) {
        return;
    }
    let model = app
        .query::<Value>("/api/settings/fireworks")
        .data
        .and_then(|s| s.get("model")?.as_str().map(|m| m.trim().to_string()))
        .unwrap_or_default();
    let run = &mut of(app).run;
    run.key_busy = true;
    run.key_error.clear();
    fn end(app: &mut App, error: String) {
        let run = &mut of(app).run;
        run.key_busy = false;
        run.key_error = error;
    }
    let test = json!({ "api_key": key });
    app.api.post::<KeyTest>(
        "/api/settings/fireworks/test",
        &test,
        move |app, _, answer| match answer {
            Ok(test) if test.ok => {
                let body = json!({ "model": model, "api_key": key });
                app.api
                    .post::<Value>("/api/settings/fireworks", &body, move |app, tx, answer| {
                        match answer {
                            Ok(_) => {
                                end(app, String::new());
                                of(app).run.key = TextEdit::default();
                                for path in [
                                    "/api/arena/providers",
                                    "/api/status",
                                    "/api/semantic",
                                    "/api/settings",
                                ] {
                                    app.api.refresh(path);
                                }
                                app.toast(
                                    format!(
                                        "Connected. {} available.",
                                        fmt::count(test.models, "model")
                                    ),
                                    false,
                                    tx,
                                );
                            }
                            Err(e) => end(app, format!("Could not save the key: {e}")),
                        }
                    });
            }
            Ok(test) => end(
                app,
                if test.error.is_empty() {
                    "Fireworks did not accept this key.".into()
                } else {
                    test.error
                },
            ),
            Err(e) => end(app, format!("Could not save the key: {e}")),
        },
    );
}

/// "Run test". It asks before anything runs code on this computer.
pub fn start_test(app: &mut App) {
    let (press, tasks) = read(app, |s| {
        let facts = Facts::of(app, &s.run);
        let ready = facts.benches.is_some() && facts.any_provider() && !facts.picked.is_empty();
        let press = logic::press(
            is_busy(app, &s.run) || !ready,
            facts.scanning,
            needs_exec(app, &s.run, &facts),
            allowed(app),
        );
        (press, s.run.tasks)
    });
    match press {
        Press::Nothing => return,
        Press::AskFirst => {
            of(app).ask = Some(Then::Test);
            return;
        }
        Press::Go => {}
    }
    let run = &mut of(app).run;
    run.error.clear();
    run.picking = false;
    run.step = Step::Preparing;
    if let Tasks::Set(id) = tasks {
        return begin(app, id);
    }
    // Make a ready-made set on first use, and make sure its tasks can run.
    let benches = app
        .query::<Vec<Bench>>("/api/benchmarks")
        .data
        .unwrap_or_default();
    match logic::set_of(tasks, &benches) {
        Some(bench) => check_preset(app, bench.id, true),
        None if tasks == Tasks::Hard => {
            app.api
                .get::<Value>("/hard-python-tests.json", |app, _, answer| match answer {
                    Ok(content) => {
                        let body = json!({ "content": content.to_string(), "format": "json" });
                        app.api.post::<Imported>(
                            "/api/benchmarks/import",
                            &body,
                            |app, _, answer| match answer {
                                Ok(made) => {
                                    app.api.refresh("/api/benchmarks");
                                    check_preset(app, made.benchmark.benchmark.id, true);
                                }
                                Err(e) => stop_start(app, e.message),
                            },
                        );
                    }
                    Err(e) => stop_start(app, e.message),
                })
        }
        None => {
            let body = json!({ "verify_now": true, "name": "Python coding tests" });
            app.api.post::<BenchDetail>(
                "/api/benchmarks/generate-python-exec",
                &body,
                |app, _, answer| match answer {
                    Ok(made) => {
                        app.api.refresh("/api/benchmarks");
                        check_preset(app, made.benchmark.id, true);
                    }
                    Err(e) => stop_start(app, e.message),
                },
            );
        }
    }
}

fn stop_start(app: &mut App, error: String) {
    let run = &mut of(app).run;
    run.step = Step::Idle;
    run.error = error;
}

/// At least one task must have passed its own check. `again`: check once more.
fn check_preset(app: &mut App, id: i64, again: bool) {
    app.api
        .get::<BenchDetail>(bench_path(id), move |app, _, answer| match answer {
            Ok(detail)
                if detail
                    .tasks
                    .iter()
                    .any(|t| t.validation_status == "validated") =>
            {
                begin(app, id)
            }
            Ok(_) if !again => stop_start(
                app,
                "These tests cannot run here. Install Python 3, or choose other tasks.".into(),
            ),
            Ok(_) => app.api.post::<Validated>(
                bench_path(id) + "/validate",
                &json!({ "run_execution_check": true }),
                move |app, _, answer| match answer {
                    Ok(_) => {
                        app.api.refresh("/api/benchmarks");
                        check_preset(app, id, false);
                    }
                    Err(e) => stop_start(app, e.message),
                },
            ),
            Err(e) => stop_start(app, e.message),
        });
}

fn begin(app: &mut App, set: i64) {
    let allow_exec = allowed(app);
    let (models, artifact, context, settings) = read(app, |s| {
        let run = &s.run;
        let settings = Settings {
            attempts: run.attempts.value(),
            limit: run.limit.value(),
            longest: run.longest.value(),
            at_once: run.at_once.value(),
            turns: run.turns.value(),
            agentic: run.agentic,
            drafts: run.drafts,
            allow_exec,
        };
        (
            Facts::of(app, run).picked,
            chosen_artifact(app, run),
            run.context,
            settings,
        )
    });
    if models.is_empty() {
        return stop_start(app, "Select at least one model.".into());
    }
    of(app).run.step = Step::Starting;
    if context {
        let Some(artifact) = artifact else {
            return stop_start(app, "Choose a context file first.".into());
        };
        let body = logic::run_body(set, &models, Some(artifact), &settings);
        app.api
            .post::<AbStarted>("/api/arena/ab-runs", &body, |app, _, answer| match answer {
                Ok(started) => {
                    stop_start(app, String::new());
                    of(app).run.open_ab = Some(started.id);
                    app.api.refresh("/api/arena/ab-runs");
                }
                Err(e) => stop_start(app, e.message),
            });
        return;
    }
    let body = logic::run_body(set, &models, None, &settings);
    app.api
        .post::<Started>("/api/arena/runs", &body, |app, tx, answer| match answer {
            Ok(started) => {
                stop_start(app, String::new());
                open_run(app, started.run_id);
                app.api.refresh("/api/arena/runs");
                tx.scroll_into_view("run-result");
            }
            Err(e) => stop_start(app, e.message),
        });
}

pub fn chosen_artifact(app: &App, run: &RunState) -> Option<i64> {
    run.artifact
        .or_else(|| artifacts(app).first().map(|a| a.id))
}

pub fn cancel_run(app: &mut App) {
    let Some(id) = read(app, |s| {
        if s.run.stopping || s.run.by_hand.is_some() {
            None
        } else {
            running_run(app, &s.run)
        }
    }) else {
        return;
    };
    of(app).run.stopping = true;
    app.api
        .post::<Value>(run_path(id) + "/cancel", &json!({}), |app, _, answer| {
            let run = &mut of(app).run;
            run.stopping = false;
            if let Err(e) = answer {
                run.error = format!("Cancel failed: {e}");
            }
            app.api.refresh("/api/arena/runs");
        });
}

/// Ask for a run again every second, while it runs and its page is open. It
/// starts when a running run comes on the page.
pub fn watch(app: &mut App, path: String) {
    let run = &mut of(app).run;
    if run.by_hand.is_some() || run.watching.as_ref() == Some(&path) {
        return;
    }
    run.watching = Some(path.clone());
    app.api.later(Duration::from_secs(1), move |app, tx| {
        ask_again(app, tx, path)
    });
}

fn ask_again(app: &mut App, tx: &mut Tx, path: String) {
    if read(app, |s| s.run.watching.as_ref() != Some(&path)) {
        return;
    }
    let on_page = matches!(
        app.route,
        Route::Compare(CompareTab::Run | CompareTab::Results)
    );
    let is_ab = path.starts_with("/api/arena/ab-runs");
    let status = if is_ab {
        app.query::<AbDetail>(&path).data.map(|d| d.status.clone())
    } else {
        app.query::<RunDetail>(&path)
            .data
            .map(|d| d.run.status.clone())
    };
    let running = status.as_deref().is_some_and(logic::is_running);
    if on_page && running {
        // A hidden window waits: it asks again when it is back.
        if tx.window_visible() {
            app.api.refresh(&path);
        }
        app.api.later(Duration::from_secs(1), move |app, tx| {
            ask_again(app, tx, path)
        });
        return;
    }
    of(app).run.watching = None;
    if status.is_some() && !running {
        app.api.refresh(if is_ab {
            "/api/arena/ab-runs"
        } else {
            "/api/arena/runs"
        });
        app.api.refresh("/api/leaderboard");
        if on_page && !is_ab {
            tx.scroll_into_view("run-result");
        }
    }
}

/// The answer "Allow and run".
pub fn allow_and_go(app: &mut App) {
    set_allowed(app, true);
    match of(app).ask.take() {
        Some(Then::Test) => start_test(app),
        Some(Then::Validate(id)) => validate_set(app, id),
        None => {}
    }
}

// ---- Results ----

pub fn sync_advisor(app: &mut App) {
    let advisor = &mut of(app).results.advisor;
    if advisor.busy {
        return;
    }
    advisor.busy = true;
    advisor.notice = None;
    app.api.post::<Synced>(
        "/api/benchmarks/model-advisor/sync-aa",
        &json!({}),
        |app, _, answer| {
            let advisor = &mut of(app).results.advisor;
            advisor.busy = false;
            advisor.notice = match answer {
                Ok(done) => Notice::good(format!(
                    "Synced {} from Artificial Analysis API v2.",
                    fmt::count(done.models_count, "model")
                )),
                Err(e) => Notice::bad(format!("AA sync unavailable: {e}")),
            };
            app.api.refresh("/api/benchmarks/model-advisor");
        },
    );
}

// ---- Task sets ----

pub fn open_set(app: &mut App, id: i64) {
    let sets = &mut of(app).sets;
    if sets.open != Some(id) {
        sets.notice = None;
        sets.read = None;
    }
    sets.open = Some(id);
    sets.edits = None;
    sets.creating = None;
}

fn end_set_job(app: &mut App, notice: Option<Notice>) {
    let sets = &mut of(app).sets;
    sets.busy = None;
    sets.notice = notice;
}

fn start_set_job(app: &mut App, job: Job) -> bool {
    let sets = &mut of(app).sets;
    if sets.busy.is_some() {
        return false;
    }
    sets.busy = Some(job);
    sets.notice = None;
    true
}

/// "Check the tasks". The check runs the code in the task set, which can come
/// from a file, so it asks first.
pub fn validate_set(app: &mut App, id: i64) {
    let Some(detail) = app.query::<BenchDetail>(&bench_path(id)).data else {
        return;
    };
    let runs = logic::runs_python(&detail.hidden_tests);
    if runs && !allowed(app) {
        of(app).ask = Some(Then::Validate(id));
        return;
    }
    if !start_set_job(app, Job::Validate) {
        return;
    }
    // The flag is always sent: without it the engine decides alone.
    app.api.post::<Validated>(
        bench_path(id) + "/validate",
        &json!({ "run_execution_check": runs }),
        |app, _, answer| {
            end_set_job(
                app,
                match answer {
                    Ok(v) => Notice::good(format!(
                        "Validation complete: {} validated, {} failed.",
                        v.validated, v.failed_validation
                    )),
                    Err(e) => Notice::bad(format!("Validation failed: {e}")),
                },
            );
            app.api.refresh("/api/benchmarks");
        },
    );
}

pub fn audit_set(app: &mut App, id: i64) {
    let model = app
        .query::<Semantic>("/api/semantic/status")
        .data
        .map(|s| s.model.clone())
        .filter(|m| !m.is_empty() && m != "unconfigured");
    if !start_set_job(app, Job::Audit) {
        return;
    }
    let body = model.map_or(json!({}), |m| json!({ "auditor_model": m }));
    app.api
        .post::<Audited>(bench_path(id) + "/audit", &body, |app, _, answer| {
            end_set_job(
                app,
                match answer {
                    Ok(a) => Notice::good(format!(
                        "Audit complete: {}, {} downgraded to draft.",
                        fmt::count(a.audited_tasks, "task"),
                        a.downgraded_tasks
                    )),
                    Err(e) => Notice::bad(format!("Audit failed: {e}")),
                },
            );
            app.api.refresh("/api/benchmarks");
        });
}

pub fn toggle_edit(app: &mut App, id: i64) {
    let detail = app.query::<BenchDetail>(&bench_path(id)).data;
    let sets = &mut of(app).sets;
    sets.notice = None;
    if sets.edits.take().is_some() {
        return;
    }
    sets.edits = detail.map(|d| {
        d.tasks
            .iter()
            .map(|t| {
                (
                    t.id,
                    TaskFields {
                        title: TextEdit::new(&t.title),
                        category: TextEdit::new(&t.category),
                        difficulty: TextEdit::new(&t.difficulty),
                        prompt: TextEdit::new(&t.prompt),
                        constraints: TextEdit::new(logic::constraints(t).join("\n")),
                    },
                )
            })
            .collect()
    });
}

pub fn save_edits(app: &mut App, id: i64) {
    let Some(detail) = app.query::<BenchDetail>(&bench_path(id)).data else {
        return;
    };
    let text = |edit: &TextEdit| edit.text.to_string();
    let Some(edits) = read(app, |s| {
        s.sets.edits.as_ref().map(|all| {
            all.iter()
                .map(|(id, f)| {
                    (
                        *id,
                        Edited {
                            title: text(&f.title),
                            category: text(&f.category),
                            difficulty: text(&f.difficulty),
                            prompt: text(&f.prompt),
                            constraints: text(&f.constraints),
                        },
                    )
                })
                .collect::<HashMap<_, _>>()
        })
    }) else {
        return;
    };
    if !start_set_job(app, Job::Save) {
        return;
    }
    let body =
        json!({ "content": logic::edited_set(&detail, &edits).to_string(), "format": "json" });
    app.api.post::<Imported>(
        "/api/benchmarks/import",
        &body,
        |app, _, answer| match answer {
            Ok(made) => {
                let id = made.benchmark.benchmark.id;
                app.api.refresh("/api/benchmarks");
                open_set(app, id);
                end_set_job(
                    app,
                    Notice::good(format!(
                        "Saved edits as new benchmark #{id} ({} tasks).",
                        made.imported_tasks
                    )),
                );
            }
            Err(e) => end_set_job(app, Notice::bad(format!("Save failed: {e}"))),
        },
    );
}

/// Asks where to save, then writes the whole set there.
pub fn export_set(app: &mut App, tx: &mut Tx, id: i64, lines: bool) {
    let _ = app;
    let ending = if lines { "jsonl" } else { "json" };
    let options = FileDialogOptions {
        title: "Export task set".into(),
        file_name: Some(format!("benchmark-{id}.{ending}")),
        ..FileDialogOptions::new()
    }
    .filter("Task set", &[ending]);
    tx.save_file(options, move |app: &mut App, answer, _| {
        let path = match answer {
            Ok(Some(path)) => path,
            Ok(None) => return,
            Err(e) => {
                of(app).sets.notice = Notice::bad(format!(
                    "Could not save a file: {e}. Use Copy JSON instead."
                ));
                return;
            }
        };
        app.api
            .get::<Value>(export_path(id), move |app, _, answer| match answer {
                Ok(set) => {
                    let text = if lines {
                        logic::as_jsonl(&set)
                    } else {
                        serde_json::to_string_pretty(&set).unwrap_or_default()
                    };
                    app.api.spawn(
                        move || {
                            std::fs::write(&path, text)
                                .map(|()| path.display().to_string())
                                .map_err(|e| e.to_string())
                        },
                        |app, _, done| {
                            of(app).sets.notice = match done {
                                Ok(path) => Notice::good(format!("Saved to {path}.")),
                                Err(e) => Notice::bad(format!("Could not save the file: {e}")),
                            };
                        },
                    );
                }
                Err(e) => of(app).sets.notice = Notice::bad(format!("Export failed: {e}")),
            });
    });
}

fn export_path(id: i64) -> String {
    bench_path(id) + "/export?format=json"
}

pub fn copy_set(app: &mut App, id: i64) {
    app.api
        .get::<Value>(export_path(id), |app, tx, answer| match answer {
            Ok(set) => {
                tx.copy(serde_json::to_string_pretty(&set).unwrap_or_default());
                app.toast("Copied the task set as JSON.", false, tx);
            }
            Err(e) => of(app).sets.notice = Notice::bad(format!("Export failed: {e}")),
        });
}

/// Reads a file into the text field, so that you see what you import.
pub fn choose_import_file(tx: &mut Tx) {
    let options = FileDialogOptions {
        title: "Import a task set".into(),
        ..FileDialogOptions::new()
    }
    .filter("Task set", &["json", "jsonl"]);
    tx.open_file(options, |app: &mut App, answer, _| {
        let path = match answer {
            Ok(Some(path)) => path,
            Ok(None) => return,
            Err(e) => {
                of(app).sets.form.notice = Notice::bad(format!(
                    "Could not open a file: {e}. Paste its text instead."
                ));
                return;
            }
        };
        let format = match path.extension().and_then(|e| e.to_str()) {
            Some("jsonl") => 2,
            Some("json") => 1,
            _ => 0,
        };
        app.api.spawn(
            move || std::fs::read_to_string(&path).map_err(|e| e.to_string()),
            move |app, _, text| {
                let form = &mut of(app).sets.form;
                match text {
                    Ok(text) => {
                        form.text = TextEdit::new(text);
                        form.format = format;
                        form.notice = None;
                    }
                    Err(e) => form.notice = Notice::bad(format!("Could not read the file: {e}")),
                }
            },
        );
    });
}

fn set_made(app: &mut App, made: &BenchDetail, tasks: i64) {
    app.api.refresh("/api/benchmarks");
    open_set(app, made.benchmark.id);
    end_set_job(
        app,
        Notice::good(format!(
            "Created benchmark \"{}\" with {}.",
            made.benchmark.name,
            fmt::count(tasks, "task")
        )),
    );
}

fn form_failed(app: &mut App, text: String) {
    let sets = &mut of(app).sets;
    sets.busy = None;
    sets.form.notice = Notice::bad(text);
}

pub const SUITES: [(&str, &str); 4] = [
    ("daily_driver", "Daily Driver"),
    ("pain_points", "Pain Points"),
    ("expensive_work", "Expensive Work"),
    ("context_efficiency", "Context Efficiency"),
];
pub const SIZES: [i64; 4] = [4, 8, 12, 16];

/// Makes a task set from the open form.
pub fn create_set(app: &mut App) {
    let Some(form) = read(app, |s| s.sets.creating) else {
        return;
    };
    let text = |of: fn(&Form) -> &TextEdit| read(app, |s| of(&s.sets.form).text.trim().to_string());
    let mut body = serde_json::Map::new();
    let mut add = |name: &str, value: String| {
        if !value.is_empty() {
            body.insert(name.into(), json!(value));
        }
    };
    let route = match form {
        0 => {
            let name = text(|f| &f.python_name);
            add(
                "name",
                if name.is_empty() {
                    "Python coding tests".into()
                } else {
                    name
                },
            );
            body.insert("verify_now".into(), json!(true));
            "/api/benchmarks/generate-python-exec"
        }
        1 => {
            let (from, to) = range_dates(
                &app.prefs.range,
                app.prefs.custom_range.as_ref(),
                Utc::now().date_naive(),
            );
            let (suite, size, vary) = read(app, |s| {
                (s.sets.form.suite, s.sets.form.size, s.sets.form.vary)
            });
            body = json!({
                "suite_type": SUITES[suite].0, "task_count": SIZES[size], "seed": text(|f| &f.seed).parse::<i64>().ok(), "use_fireworks_params": vary,
                "capability_weights": null, "fingerprint_method": "deterministic", "period_from": from, "period_to": to,
            }).as_object().cloned().unwrap_or_default();
            "/api/benchmarks/generate-personalized"
        }
        DESCRIPTION => {
            add("description", text(|f| &f.description));
            add("name", text(|f| &f.name));
            add("difficulty", text(|f| &f.difficulty));
            add("language", text(|f| &f.language));
            add("category", text(|f| &f.category));
            if let Some(count) = read(app, |s| s.sets.form.count.as_i64()).filter(|c| *c > 0) {
                body.insert("count".into(), json!(count));
            }
            "/api/benchmarks/generate-nl"
        }
        SESSION => {
            add("session_id", text(|f| &f.session));
            add("name", text(|f| &f.session_name));
            add("language", text(|f| &f.session_language));
            "/api/benchmarks/from-session"
        }
        _ => {
            add("content", text(|f| &f.text));
            match read(app, |s| s.sets.form.format) {
                1 => add("format", "json".into()),
                2 => add("format", "jsonl".into()),
                _ => {}
            }
            "/api/benchmarks/import"
        }
    };
    if !start_set_job(app, Job::Create) {
        return;
    }
    of(app).sets.form.notice = None;
    if route.ends_with("/import") {
        app.api
            .post::<Imported>(route, &body, |app, _, answer| match answer {
                Ok(made) => set_made(app, &made.benchmark, made.imported_tasks),
                Err(e) => form_failed(app, e.message),
            });
        return;
    }
    let before = match form {
        0 => "Could not generate executable Python suite: ",
        1 => "Generation failed: ",
        _ => "",
    };
    app.api
        .post::<BenchDetail>(route, &body, move |app, _, answer| match answer {
            Ok(made) => set_made(app, &made, made.tasks.len() as i64),
            Err(e) => form_failed(app, format!("{before}{e}")),
        });
}

/// The first and last day of the period of Home and Trends.
fn range_dates(
    range: &str,
    custom: Option<&(String, String)>,
    today: NaiveDate,
) -> (Option<String>, Option<String>) {
    let back = |days: u64| Some(today.checked_sub_days(Days::new(days)).unwrap_or(today));
    let from = match range {
        "custom" => {
            return custom.map_or((None, None), |(from, to)| {
                (Some(from.clone()), Some(to.clone()))
            });
        }
        "today" => Some(today),
        "24h" => back(1),
        "7d" => back(6),
        "30d" => back(29),
        "90d" => back(89),
        "180d" => back(179),
        "365d" => back(364),
        "this_month" => today.with_day(1),
        _ => return (None, None),
    };
    (from.map(|d| d.to_string()), Some(today.to_string()))
}

/// "Run a test with it".
pub fn test_with(app: &mut App, set: i64) {
    let benches = app
        .query::<Vec<Bench>>("/api/benchmarks")
        .data
        .unwrap_or_default();
    let run = &mut of(app).run;
    run.tasks = logic::tasks_of(set, &benches);
    run.error.clear();
    app.go(Route::Compare(CompareTab::Run));
}

// ---- Commit replay ----

pub fn env_path(id: i64) -> String {
    format!("/api/environments/{id}")
}

pub fn open_env(app: &mut App, id: i64) {
    let replay = &mut of(app).replay;
    replay.open = Some(id);
    replay.panel = Panel::default();
    app.api.get::<Env>(env_path(id), move |app, _, answer| {
        // The fields of the drawer start with what is saved.
        let replay = &mut of(app).replay;
        if let (true, false, Ok(env)) = (replay.open == Some(id), replay.panel.filled, answer) {
            replay.panel.base = TextEdit::new(env.base_commit);
            replay.panel.verify = TextEdit::new(env.verify_cmd);
            replay.panel.filled = true;
        }
    });
}

fn start_work(app: &mut App, work: Work) -> Option<i64> {
    let replay = &mut of(app).replay;
    if replay.busy.is_some() {
        return None;
    }
    let id = replay.open?;
    replay.busy = Some(work);
    replay.panel.notice = None;
    Some(id)
}

/// Ends the work, and gives the drawer when it still shows this environment.
fn end_work(app: &mut App, id: i64) -> Option<&mut Panel> {
    app.api.refresh("/api/environments");
    let replay = &mut of(app).replay;
    replay.busy = None;
    (replay.open == Some(id)).then_some(&mut replay.panel)
}

pub fn discover(app: &mut App) {
    let replay = &mut of(app).replay;
    if replay.busy.is_some() {
        return;
    }
    replay.busy = Some(Work::Discover);
    replay.notice = None;
    app.api.post::<Discovered>(
        "/api/environments/discover",
        &json!({}),
        |app, _, answer| {
            let replay = &mut of(app).replay;
            replay.busy = None;
            replay.notice = match answer {
                Ok(d) => Notice::good(format!(
                    "Discovery complete: {} found, {} upserted.",
                    fmt::count(d.candidates.len() as i64, "candidate"),
                    d.upserted
                )),
                Err(e) => Notice::bad(format!("Discovery failed: {e}")),
            };
            app.api.refresh("/api/environments");
        },
    );
}

fn typed(app: &App, of: fn(&Panel) -> &TextEdit) -> Option<String> {
    let text = read(app, |s| of(&s.replay.panel).text.trim().to_string());
    (!text.is_empty()).then_some(text)
}

pub fn mine(app: &mut App) {
    let Some(id) = start_work(app, Work::Mine) else {
        return;
    };
    let body = typed(app, |p| &p.base).map_or(json!({}), |base| json!({ "base_commit": base }));
    app.api
        .post::<Mined>(env_path(id) + "/mine-git", &body, move |app, _, answer| {
            let Some(panel) = end_work(app, id) else {
                return;
            };
            match answer {
                Ok(m) => {
                    let short = |sha: &str| sha.chars().take(10).collect::<String>();
                    panel.notice = Notice::good(format!(
                        "Mined episode: base {} to end {}. Test patch and code patch separated.",
                        short(&m.base_commit),
                        short(&m.end_commit),
                    ));
                    if !m.base_commit.is_empty() {
                        panel.base = TextEdit::new(&m.base_commit);
                    }
                    panel.mined = Some(Rc::new(m));
                }
                Err(e) => panel.notice = Notice::bad(format!("Mine failed: {e}")),
            }
        });
}

/// Runs the test command before and after the fix. Only with the tick.
pub fn verify(app: &mut App) {
    if !read(app, |s| s.replay.panel.confirmed) {
        of(app).replay.panel.notice =
            Notice::bad("Confirm isolated temporary worktree execution first.");
        return;
    }
    let Some(id) = start_work(app, Work::Verify) else {
        return;
    };
    let body = json!({ "confirm_execution": true, "timeout_secs": 60, "prefer_docker": false });
    app.api.post::<Proof>(env_path(id) + "/verify-gate", &body, move |app, _, answer| {
        let Some(panel) = end_work(app, id) else { return };
        match answer {
            Ok(proof) => {
                panel.notice = Notice::good(if proof.verified_fail_to_pass {
                    "Fail-to-pass verification passed. Environment promoted to verified."
                } else {
                    "Verification did not prove fail-before / pass-after. Environment was not promoted."
                });
                panel.confirmed = false;
                panel.proof = Some(Rc::new(proof));
            }
            Err(e) => panel.notice = Notice::bad(format!("Verify gate failed: {e}")),
        }
    });
}

pub fn compile(app: &mut App) {
    let Some(id) = start_work(app, Work::Compile) else {
        return;
    };
    let mode = if read(app, |s| s.replay.panel.guided) {
        "guided"
    } else {
        "blind_repo_tree"
    };
    app.api.post::<BenchDetail>(
        env_path(id) + "/compile-benchmark",
        &json!({ "dry_run": false, "context_mode": mode }),
        move |app, _, answer| {
            app.api.refresh("/api/benchmarks");
            let Some(panel) = end_work(app, id) else {
                return;
            };
            match answer {
                Ok(set) => {
                    let status = set
                        .tasks
                        .first()
                        .map_or("draft", |t| &*t.validation_status)
                        .to_string();
                    panel.notice = Notice::good(format!(
                        "Compiled executable benchmark #{} ({status}).",
                        set.benchmark.id
                    ));
                    panel.compiled = Some((set.benchmark.id, set.tasks.len() as i64, status));
                }
                Err(e) => panel.notice = Notice::bad(format!("Compile failed: {e}")),
            }
        },
    );
}

fn fields(app: &App) -> Value {
    json!({ "base_commit": typed(app, |p| &p.base), "verify_cmd": typed(app, |p| &p.verify) })
}

pub fn save_env(app: &mut App) {
    let Some(id) = start_work(app, Work::Save) else {
        return;
    };
    let body = fields(app);
    app.api.patch::<Value>(env_path(id), &body, move |app, _, answer| {
        let Some(panel) = end_work(app, id) else { return };
        panel.notice = match answer {
            Ok(_) => Notice::good("Saved base commit and verify command. Checklist and readiness were recomputed."),
            Err(e) => Notice::bad(format!("Save failed: {e}")),
        };
    });
}

pub fn preflight(app: &mut App) {
    let Some(id) = start_work(app, Work::Preflight) else {
        return;
    };
    of(app).replay.panel.checked = None;
    let body = fields(app);
    app.api
        .post::<Preflight>(env_path(id) + "/preflight", &body, move |app, _, answer| {
            let Some(panel) = end_work(app, id) else {
                return;
            };
            match answer {
                Ok(p) => panel.checked = Some(Rc::new(p)),
                Err(e) => panel.notice = Notice::bad(e.message),
            }
        });
}

pub fn export_env(app: &mut App) {
    let Some(id) = start_work(app, Work::Export) else {
        return;
    };
    app.api
        .get::<Value>(env_path(id) + "/export", move |app, _, answer| {
            let Some(panel) = end_work(app, id) else {
                return;
            };
            match answer {
                Ok(manifest) => {
                    panel.manifest = Some(
                        serde_json::to_string_pretty(&manifest)
                            .unwrap_or_default()
                            .into(),
                    )
                }
                Err(e) => panel.notice = Notice::bad(format!("Export failed: {e}")),
            }
        });
}

/// Fills the form "From a description" with what the environment tests.
pub fn send_to_sets(app: &mut App, id: i64) {
    let state = of(app);
    state.replay.open = None;
    state.sets.creating = Some(DESCRIPTION);
    state.sets.form.notice = None;
    app.go(Route::Compare(CompareTab::Sets));
    app.api
        .get::<Value>(env_path(id) + "/export", move |app, _, answer| {
            let form = &mut of(app).sets.form;
            let manifest = match answer {
                Ok(manifest) => manifest,
                Err(e) => {
                    form.notice = Notice::bad(format!("Could not load environment manifest: {e}"));
                    return;
                }
            };
            let (name, language, description) = logic::prefill(&manifest);
            form.name = TextEdit::new(name);
            form.language = TextEdit::new(language);
            form.description = TextEdit::new(description);
            let origin = manifest
                .get("origin_label")
                .and_then(Value::as_str)
                .unwrap_or("reconstructed");
            form.notice = Notice::good(format!(
                "Prefilled from environment #{id} ({origin}). Review and generate."
            ));
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periods_have_the_days_of_the_original() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 25).unwrap();
        let days = |range| range_dates(range, None, today);
        assert_eq!(
            days("30d"),
            (Some("2026-11-26".into()), Some("2026-12-25".into()))
        );
        assert_eq!(
            days("24h"),
            (Some("2026-12-24".into()), Some("2026-12-25".into()))
        );
        assert_eq!(days("all"), (None, None));
        let custom = ("2026-01-02".to_string(), "2026-01-03".to_string());
        assert_eq!(
            range_dates("custom", Some(&custom), today),
            (Some("2026-01-02".into()), Some("2026-01-03".into()))
        );
    }
}
