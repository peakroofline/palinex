//! Measures the app for `bench/`. See `bench/HOOKS.md` for the format. Nothing
//! here runs without `PALINEX_BENCH`.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, Write};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use px_ui::{App, Route, ThemeChoice};
use rune::{ElementInfo, FrameEncoded, FrameOutcome, FrameSkip, Key, KeyEvent, Tx};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{desktop, palette, sidebar};

struct Bench {
    file: Mutex<File>,
    zero: Instant,
    engine: OnceLock<()>,
}

static BENCH: OnceLock<Bench> = OnceLock::new();

#[derive(Clone, Debug, Deserialize)]
struct Step {
    #[serde(rename = "do")]
    act: String,
    id: Option<Value>,
    #[serde(default)]
    to: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    by: f32,
    ms: Option<u64>,
    settle_ms: Option<u64>,
    every_ms: Option<u64>,
    #[serde(default)]
    on: bool,
    #[serde(default)]
    of: String,
    #[serde(default)]
    name: String,
}

struct Running {
    step: Step,
    began: Instant,
    /// The page or answer is there; the step ends then.
    ends: Option<Instant>,
    typed: usize,
    /// Key and first offset of the scroll area.
    scroll: Option<(String, f32)>,
}

#[derive(Default)]
struct Run {
    steps: VecDeque<Step>,
    from_input: bool,
    number: usize,
    now: Option<Running>,
    frames: bool,
    data: bool,
    first_frame: bool,
    /// What the newest build of the view shows, and whether all of it is there.
    page: Option<(&'static str, bool)>,
    /// The page that waits for its data, since when.
    waits: Option<Option<Instant>>,
    route: Option<Route>,
    drawn: Option<Instant>,
    input: Option<Instant>,
    closed: bool,
    /// When all data of the page was there, drawn or not.
    complete: Option<Instant>,
    /// Windows said that the window is covered or minimized, so it draws nothing.
    covered: bool,
}

thread_local! { static RUN: RefCell<Run> = RefCell::default(); }

pub fn is_on() -> bool {
    BENCH.get().is_some()
}

/// The first line of `main`.
pub fn start() {
    let Some(path) = std::env::var_os("PALINEX_BENCH") else {
        return;
    };
    let age = rune::process_age().unwrap_or_default();
    let file = File::options()
        .append(true)
        .create(true)
        .open(&path)
        .expect("PALINEX_BENCH names a file");
    let _ = BENCH.set(Bench {
        file: Mutex::new(file),
        zero: Instant::now() - age,
        engine: OnceLock::new(),
    });
    mark("main", Instant::now(), json!({}));
}

fn write(mut line: Value, extra: Value) {
    let Some(bench) = BENCH.get() else { return };
    if let (Some(line), Value::Object(extra)) = (line.as_object_mut(), extra) {
        line.extend(extra);
    }
    let _ = writeln!(bench.file.lock().unwrap(), "{line}");
}

fn ms(at: Instant) -> f64 {
    BENCH
        .get()
        .map_or(0.0, |b| round(at.saturating_duration_since(b.zero)))
}

fn round(time: Duration) -> f64 {
    (time.as_secs_f64() * 1e6).round() / 1e3
}

fn mark(name: &str, at: Instant, extra: Value) {
    let since = at.elapsed();
    let unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .saturating_sub(since);
    let mut line = json!({ "mark": name, "ms": ms(at), "unix_ms": round(unix) });
    if let Some(now) = monotonic() {
        line["t"] = json!(now - since.as_nanos() as u64);
    }
    write(line, extra);
}

#[cfg(target_os = "linux")]
fn monotonic() -> Option<u64> {
    #[repr(C)]
    struct Time {
        seconds: i64,
        nanos: i64,
    }
    unsafe extern "C" {
        fn clock_gettime(clock: i32, time: *mut Time) -> i32;
    }
    const CLOCK_MONOTONIC: i32 = 1;
    let mut time = Time {
        seconds: 0,
        nanos: 0,
    };
    // SAFETY: `Time` has the layout of `timespec` on 64-bit Linux.
    (unsafe { clock_gettime(CLOCK_MONOTONIC, &mut time) } == 0)
        .then_some(time.seconds as u64 * 1_000_000_000 + time.nanos as u64)
}

#[cfg(not(target_os = "linux"))]
fn monotonic() -> Option<u64> {
    None
}

pub fn engine_ready() {
    if let Some(bench) = BENCH.get()
        && bench.engine.set(()).is_ok()
    {
        mark("engine_ready", Instant::now(), json!({}));
    }
}

/// Hear the frames of the window.
pub fn watch(window: rune::App<App>) -> rune::App<App> {
    if !is_on() {
        return window;
    }
    let steps = std::env::var("PALINEX_BENCH_STEPS").unwrap_or_default();
    RUN.with_borrow_mut(|run| match steps.as_str() {
        "" => {}
        "-" => {
            run.from_input = true;
            std::thread::spawn(read_input);
        }
        path => {
            let text = std::fs::read_to_string(path).expect("PALINEX_BENCH_STEPS names a file");
            run.steps = serde_json::from_str(&text).expect("the steps are a JSON list");
            run.frames = true;
            crate::bench_top::on_top();
            std::thread::spawn(|| {
                std::thread::sleep(start_limit());
                send(|app, _| {
                    if RUN.with_borrow(|run| !run.data) {
                        let mut why = state(app);
                        why["text"] = json!("no data");
                        mark("step_timeout", Instant::now(), why);
                    }
                });
            });
        }
    });
    window.on_frame_encoded(frame)
}

fn read_input() {
    for line in std::io::stdin()
        .lock()
        .lines()
        .map_while(Result::ok)
        .filter(|l| !l.trim().is_empty())
    {
        match serde_json::from_str::<Step>(&line) {
            Ok(step) => send(move |_, _| RUN.with_borrow_mut(|run| run.steps.push_back(step))),
            Err(error) => eprintln!("not a step: {error}"),
        }
    }
}

fn send(update: impl FnOnce(&mut App, &mut Tx) + Send + 'static) {
    while desktop::get().is_none() {
        std::thread::sleep(Duration::from_millis(5));
    }
    desktop::get().unwrap().mailbox.send(update);
}

fn page_name(route: &Route) -> &'static str {
    use px_ui::route::Section;
    match route {
        Route::Session(_) => "session",
        Route::Work {
            project: Some(_), ..
        } => "project",
        _ => match route.section() {
            Section::Home => "home",
            Section::Work => "work",
            Section::Trends => "trends",
            Section::Compare => "compare",
            Section::Doctor => "doctor",
            Section::Settings => "settings",
        },
    }
}

/// The view was built. `frame` follows when it is on the screen.
pub fn built(app: &App) {
    if is_on() {
        let ready = app.api.is_connected() && !app.api.is_loading();
        let first = RUN.with_borrow_mut(|run| {
            let first = ready && !run.data && run.complete.is_none();
            run.page = Some((page_name(&app.route), ready));
            run.complete = if ready {
                run.complete.or(Some(Instant::now()))
            } else {
                None
            };
            first
        });
        // `poll` watches that this page is drawn.
        if first {
            wake();
        }
    }
}

/// A letter was typed, so the next frame answers it.
pub fn typed() {
    RUN.with_borrow_mut(|run| run.input = Some(Instant::now()));
}

pub fn closed() {
    RUN.with_borrow_mut(|run| run.closed = true);
}

fn wake() {
    if let Some(desktop) = desktop::get() {
        desktop.mailbox.send(|_, _| ())
    }
}

fn frame(frame: &FrameEncoded) {
    if frame.outcome() == FrameOutcome::Skipped {
        RUN.with_borrow_mut(|run| run.covered = frame.skipped() == Some(FrameSkip::Covered));
    }
    // An unchanged frame has nothing new to draw: the page is already on the
    // screen. Without glass, the last answer of a page often changes nothing.
    let unchanged = frame.outcome() == FrameOutcome::Unchanged;
    if unchanged {
        RUN.with_borrow_mut(|run| {
            if run.first_frame {
                page_shown(run, frame.at());
            }
        });
    }
    if frame.outcome() != FrameOutcome::Drawn {
        return;
    }
    let at = frame.present_returned().unwrap_or(frame.at());
    RUN.with_borrow_mut(|run| {
        run.closed = false;
        run.covered = false;
        let step = run.now.as_ref().map(|now| now.step.clone());
        if !std::mem::replace(&mut run.first_frame, true) {
            mark("window_shown", frame.started().unwrap_or(at), json!({}));
            mark("first_frame", at, json!({}));
            wake();
        }
        if run.frames {
            let (build, draw) = (frame.update_ms().unwrap_or(0.0), frame.encode_ms().unwrap_or(0.0));
            let three = |v: f64| (v * 1e3).round() / 1e3;
            let mut line = json!({ "frame": frame.seq(), "step": step.as_ref().map(|_| run.number), "ms": ms(at),
                "cpu_ms": three(build + draw), "build_ms": three(build), "draw_ms": three(draw) });
            if let Some(before) = run.drawn { line["gap_ms"] = json!(round(at.saturating_duration_since(before))) }
            if let Some(input) = run.input.take() { line["input_ms"] = json!(round(at.saturating_duration_since(input))) }
            write(line, id_of(step.as_ref()));
        }
        run.drawn = Some(at);
        page_shown(run, at);
    });
}

/// The page is on the screen. Says so once, when all its data is there.
fn page_shown(run: &mut Run, at: Instant) {
    let Some((page, true)) = run.page else { return };
    let Some(since) = run.waits.take() else {
        return;
    };
    if page == "home" && !run.data {
        mark("first_data", at, json!({}));
    }
    run.data = true;
    let mut extra = json!({ "page": page });
    if let Some(since) = since {
        extra["since_go_ms"] = json!(round(at.saturating_duration_since(since)));
    }
    let step = run.now.as_ref().map(|now| &now.step);
    if let (Some(all), Value::Object(id)) = (extra.as_object_mut(), id_of(step)) {
        all.extend(id);
    }
    mark("page_ready", at, extra);
    wake();
}

fn id_of(step: Option<&Step>) -> Value {
    match step.and_then(|s| s.id.clone()) {
        Some(id) => json!({ "id": id }),
        None => json!({}),
    }
}

/// Runs the steps. True when the view must build again.
pub fn poll(app: &mut App, tx: &mut Tx) -> bool {
    let start = RUN.with_borrow_mut(|run| {
        // The first page is complete, but Windows does not draw it.
        if !run.data
            && run.waits.is_some()
            && let Some(at) = run.complete
        {
            let left = UNDRAWN.saturating_sub(at.elapsed());
            if left.is_zero() {
                run.waits = None;
                run.data = true;
                let extra = json!({ "drawn": false, "covered": run.covered });
                mark("first_data", at, extra.clone());
                mark("page_ready", at, extra);
            } else {
                tx.wake_after(left);
            }
        }
        // A click changes the page too.
        if run.route.as_ref() != Some(&app.route) {
            let first = run.route.replace(app.route.clone()).is_none();
            run.waits = Some((!first).then(Instant::now));
            run.page = None;
            run.complete = None;
        }
        if run.first_frame
            && !run.data
            && run.input.is_none()
            && !run.from_input
            && run.steps.is_empty()
        {
            return None;
        }
        if run.now.is_some() || !(run.data || run.from_input && run.first_frame) {
            return None;
        }
        let step = run.steps.pop_front()?;
        run.now = Some(Running {
            step: step.clone(),
            began: Instant::now(),
            ends: None,
            typed: 0,
            scroll: None,
        });
        Some((step, run.number))
    });
    let mut changed = false;
    if let Some((step, number)) = start {
        line("step_start", &step, number);
        changed = begin(app, tx, &step);
    }
    let done = go_on(app, tx, &mut changed);
    if done {
        let (step, number) = RUN.with_borrow_mut(|run| {
            let step = run.now.take().map(|now| now.step);
            run.number += 1;
            (step, run.number - 1)
        });
        if let Some(step) = step {
            line("step_end", &step, number)
        }
        tx.wake_after(Duration::ZERO);
    }
    changed
}

fn line(name: &str, step: &Step, number: usize) {
    let mut extra = json!({ "step": number, "do": step.act });
    if let Some(id) = &step.id {
        extra["id"] = id.clone()
    }
    mark(name, Instant::now(), extra);
}

fn end_in(time: u64) {
    RUN.with_borrow_mut(|run| {
        if let Some(now) = &mut run.now {
            now.ends = Some(Instant::now() + Duration::from_millis(time))
        }
    });
}

fn begin(app: &mut App, tx: &mut Tx, step: &Step) -> bool {
    let wait_for_page = || {
        RUN.with_borrow_mut(|run| {
            run.waits = Some(Some(Instant::now()));
            run.page = None;
            run.complete = None;
            run.input = Some(Instant::now());
        })
    };
    match step.act.as_str() {
        "go" => {
            wait_for_page();
            let route = Route::parse(&step.to);
            if matches!(route, Route::Work { project: None, .. }) {
                sidebar::open_section(app, route.section())
            } else {
                app.go(route)
            }
            RUN.with_borrow_mut(|run| run.route = Some(app.route.clone()));
        }
        "period" => {
            wait_for_page();
            app.set_prefs(|p| p.range = step.to.clone());
        }
        "scroll" => {
            typed();
            tx.read_elements(|_: &mut App, all, tx| {
                let Some(key) = main_scroll(all).and_then(|e| e.key.clone()) else {
                    return end_in(0);
                };
                tx.read_scroll_offset(key.clone(), move |_: &mut App, at, tx| {
                    RUN.with_borrow_mut(|run| {
                        if let Some(now) = &mut run.now {
                            now.began = Instant::now();
                            now.scroll = Some((key, at.map_or(0.0, |p| p.offset[1])));
                        }
                    });
                    tx.wake_after(Duration::ZERO);
                });
            });
            return false;
        }
        "search" => palette::open(app, tx),
        "close_search" => {
            palette::close(app, tx);
            end_in(400)
        }
        "sidebar" => {
            typed();
            sidebar::toggle(app);
            end_in(600)
        }
        "theme" => {
            typed();
            let pick = if step.to == "light" {
                ThemeChoice::Light
            } else {
                ThemeChoice::Dark
            };
            app.set_prefs(|p| p.theme = pick);
            end_in(400);
        }
        "hide" => {
            crate::window::leave(app, tx);
            return false;
        }
        "show" => {
            typed();
            if let Some(desktop) = desktop::get() {
                desktop.window.open()
            }
            return false;
        }
        "wait" => {
            end_in(step.ms.unwrap_or(0));
            return false;
        }
        "frames" => {
            RUN.with_borrow_mut(|run| run.frames = step.on);
            end_in(0)
        }
        "rect" => {
            let (of, id) = (step.of.clone(), id_of(Some(step)));
            tx.read_elements(move |_: &mut App, all, tx| {
                let found = if of == "main-scroll" { main_scroll(all) } else { all.iter().find(|e| !e.exiting && e.key.as_deref() == Some(&of)) };
                let mut extra = match found {
                    Some(e) => json!({ "of": of, "x": e.rect[0], "y": e.rect[1], "w": e.rect[2], "h": e.rect[3] }),
                    None => json!({ "of": of, "missing": true }),
                };
                if let (Some(extra), Value::Object(id)) = (extra.as_object_mut(), id) { extra.extend(id) }
                mark("rect", Instant::now(), extra);
                end_in(0);
                tx.wake_after(Duration::ZERO);
            });
            return false;
        }
        "info" => {
            info(app, id_of(Some(step)));
            end_in(0)
        }
        "mark" => {
            let mut extra = json!({ "name": step.name });
            if let Some(id) = &step.id {
                extra["id"] = id.clone()
            }
            mark("name", Instant::now(), extra);
            end_in(0);
        }
        "quit" => {
            line("step_end", step, RUN.with_borrow(|run| run.number));
            tx.quit()
        }
        other => {
            eprintln!("unknown step {other}");
            end_in(0)
        }
    }
    true
}

/// True when the step that runs is done.
fn go_on(app: &mut App, tx: &mut Tx, changed: &mut bool) -> bool {
    let settled = palette::is_settled(app);
    RUN.with_borrow_mut(|run| {
        let Some(now) = &mut run.now else { return false };
        let age = now.began.elapsed();
        if let Some(ends) = now.ends {
            let left = ends.saturating_duration_since(Instant::now());
            if !left.is_zero() { tx.wake_after(left) }
            return left.is_zero();
        }
        match now.step.act.as_str() {
            "go" | "period" if run.waits.is_none() => {
                let settle = Duration::from_millis(now.step.settle_ms.unwrap_or(400));
                now.ends = Some(Instant::now() + settle);
                tx.wake_after(settle);
            }
            "scroll" => {
                let Some((key, from)) = &now.scroll else { return false };
                let part = (age.as_secs_f32() * 1000.0 / now.step.ms.unwrap_or(1000).max(1) as f32).min(1.0);
                tx.scroll_to_y(key.clone(), from + now.step.by * part);
                tx.wake_after(Duration::ZERO);
                return part >= 1.0;
            }
            "search" => {
                let every = Duration::from_millis(now.step.every_ms.unwrap_or(90));
                if let Some(letter) = now.step.text.chars().nth(now.typed) {
                    let due = every * (now.typed as u32 + 1);
                    if age >= due {
                        now.typed += 1;
                        run.input = Some(Instant::now());
                        tx.send_key(KeyEvent { key: Key::Text(letter.to_string()), mods: Default::default() });
                        tx.wake_after(every);
                        *changed = true;
                    } else {
                        tx.wake_after(due - age);
                    }
                } else if settled {
                    now.ends = Some(Instant::now() + Duration::from_millis(100));
                    tx.wake_after(Duration::from_millis(100));
                }
            }
            // Complete, but Windows does not draw it. Go on, and say so.
            "go" | "period" if run.waits.is_some() && run.complete.is_some_and(|at| at.elapsed() > UNDRAWN) => {
                let at = run.complete.unwrap();
                let since = run.waits.take().flatten().unwrap_or(now.began);
                mark("page_ready", at, json!({ "page": page_name(&app.route), "since_go_ms": round(at.saturating_duration_since(since)), "drawn": false, "covered": run.covered }));
                tx.wake_after(Duration::ZERO);
            }
            "hide" => if run.closed { return true },
            "show" if !run.closed => { return true },
            _ => {}
        }
        if age > step_limit() {
            let mut why = state_of(app, run.covered, run.drawn, run.complete.is_some());
            (why["step"], why["do"]) = (json!(run.number), json!(now.step.act));
            run.waits = None;
            mark("step_timeout", Instant::now(), why);
            return true;
        }
        tx.wake_after(Duration::from_millis(50));
        false
    })
}

/// How long a complete page may stay undrawn.
const UNDRAWN: Duration = Duration::from_secs(2);

/// The first page may take longer than the others: its reports can be new.
fn start_limit() -> Duration {
    step_limit().max(Duration::from_secs(180))
}

/// Why a page is not ready.
fn state(app: &App) -> Value {
    RUN.with_borrow(|run| state_of(app, run.covered, run.drawn, run.complete.is_some()))
}

fn state_of(app: &App, covered: bool, drawn: Option<Instant>, complete: bool) -> Value {
    let mut waits_for: Vec<String> = app.api.pending().iter().map(|path| kind_of(path)).collect();
    waits_for.sort();
    json!({ "waits_for": waits_for, "visible": !covered, "complete": complete, "last_drawn_ms_ago": drawn.map(|at| round(at.elapsed())) })
}

/// How long a step may take: 20 seconds, or `PALINEX_BENCH_LIMIT`.
fn step_limit() -> Duration {
    static LIMIT: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        Duration::from_secs(
            std::env::var("PALINEX_BENCH_LIMIT")
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(20),
        )
    })
}

/// A path without ids and parameters, so that a result names no session.
fn kind_of(path: &str) -> String {
    let plain =
        |part: &str| part.len() <= 24 && part.chars().all(|c| c.is_ascii_lowercase() || c == '-');
    path.split('?')
        .next()
        .unwrap_or_default()
        .split('/')
        .map(|part| if plain(part) { part } else { "*" })
        .collect::<Vec<_>>()
        .join("/")
}

#[test]
fn a_result_names_no_session() {
    assert_eq!(
        kind_of("/api/sessions/claude_code:Ab-12?limit=5&q=secret"),
        "/api/sessions/*"
    );
    assert_eq!(
        kind_of("/api/abandoned-work?project_id=3"),
        "/api/abandoned-work"
    );
}

/// The scroll area of the page: the largest one.
fn main_scroll(all: &[ElementInfo]) -> Option<&ElementInfo> {
    let area = |e: &&ElementInfo| (e.rect[2] * e.rect[3]) as i64;
    all.iter()
        .filter(|e| e.scroll_axes[1] && !e.exiting && e.key.is_some())
        .max_by_key(area)
}

fn info(app: &App, extra: Value) {
    let adapter = desktop::get().and_then(|d| d.window.gpu_adapter_info());
    let place = app.slot::<crate::shell::Shell>().and_then(|s| s.place);
    let mut all = json!({
        "version": env!("CARGO_PKG_VERSION"), "renderer": if adapter.is_some() { "gpu" } else { "cpu" },
        "adapter": adapter.map(|a| format!("{} ({:?})", a.name, a.backend)), "glass": app.prefs.glass,
        "profile": if cfg!(debug_assertions) { "debug" } else { "release" },
        "width": place.map(|p| p.content_size.0), "height": place.map(|p| p.content_size.1), "scale": place.map(|p| p.scale),
    });
    if let (Some(all), Value::Object(extra)) = (all.as_object_mut(), extra) {
        all.extend(extra)
    }
    mark("info", Instant::now(), all);
}
