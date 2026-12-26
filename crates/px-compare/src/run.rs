//! "Run a test": choose tasks, choose models, run, and read the result.

use px_ui::route::CompareTab;
use px_ui::theme::size;
use px_ui::widgets::{self, Look};
use px_ui::{App, Route, Screen, Theme, float, fmt, icons};
use rune::{El, col, el, row, text};
use rune_kit::TextInput;

use crate::data::AbRow;
use crate::logic;
use crate::parts::{self, message, note};
use crate::result;
use crate::state::{self, Compare, Facts, List, RunState, Step, Then, of};

pub fn view(app: &App, state: &Compare, t: &Theme, tabs: Option<El>) -> Screen {
    let run = &state.run;
    let facts = Facts::of(app, run);
    let mut layer = Vec::new();
    let about = if run.context {
        "Run the same tasks with and without a file such as AGENTS.md, to see if it helps."
    } else {
        "Give the same tasks to several models and see which one wins."
    };
    let head = row()
        .w_full()
        .flex_wrap()
        .center_y()
        .gap(12.0)
        .child(widgets::segmented(
            t,
            "mode",
            &["Compare models", "Test a context file"],
            usize::from(run.context),
            |app, i, _| of(app).run.context = i == 1,
        ))
        .child(note(t, about).shrink());
    let mut steps = vec![
        step(
            t,
            1,
            "Choose tasks",
            "Every answer is checked automatically.",
            tasks(t, run, &facts),
        ),
        step(
            t,
            2,
            "Choose agents and models",
            "",
            models(app, t, run, &facts),
        ),
    ];
    if run.context {
        steps.push(step(
            t,
            3,
            "Choose the context file",
            "",
            context_file(app, state, t, &mut layer),
        ));
    }
    steps.push(step(
        t,
        if run.context { 4 } else { 3 },
        "Run",
        "",
        go(app, t, run, &facts),
    ));
    let steps = col().key("steps").gap(24.0).children(steps);
    let body = if run.context {
        col()
            .w_full()
            .gap(24.0)
            .child(steps.w_full().max_w(760.0))
            .children(ab_result(app, state, t, &mut layer))
    } else {
        // Side by side when both fit, else one below the other.
        row()
            .w_full()
            .flex_wrap()
            .items_start()
            .gap(28.0)
            .child(steps.grow(1.0).flex_basis(350.0))
            .child(
                el().key("run-result")
                    .grow(3.0)
                    .flex_basis(500.0)
                    .min_w(0.0)
                    .child(result::section(app, run, t, true)),
            )
    };
    layer.extend(result::drawer(app, run, t));
    Screen {
        body: widgets::page(t, "compare run", tabs.into_iter().chain([head, body])),
        layer,
    }
}

fn step(t: &Theme, number: usize, title: &str, about: &str, body: Vec<El>) -> El {
    let badge = el()
        .size(24.0, 24.0)
        .center()
        .radius(12.0)
        .fill(t.text.alpha(0.10))
        .child(text(number.to_string()).font(size::SMALL).color(t.text))
        .a11y_hidden();
    let head = row()
        .w_full()
        .flex_wrap()
        .center_y()
        .gap(10.0)
        .min_h(24.0)
        .child(widgets::heading(t, title));
    let head = if about.is_empty() {
        head
    } else {
        head.child(note(t, about))
    };
    row()
        .key(title)
        .w_full()
        .items_start()
        .gap(12.0)
        .child(badge)
        .child(col().grow(1.0).w(0.0).gap(11.0).child(head).children(body))
}

fn tasks(t: &Theme, run: &RunState, facts: &Facts) -> Vec<El> {
    let cards = logic::task_cards(facts.benches());
    let all = cards.len();
    let shown: Vec<_> = cards
        .into_iter()
        .enumerate()
        .filter(|(i, c)| run.all_sets || *i < 3 || c.0 == run.tasks)
        .map(|c| c.1)
        .collect();
    let hidden = all - shown.len();
    let mut grid: Vec<El> = shown
        .into_iter()
        .map(|(tasks, title, about)| {
            parts::pick_card(
                t,
                &format!("tasks {tasks:?}"),
                &title,
                &about,
                run.tasks == tasks,
                false,
                move |app, _| {
                    let run = &mut of(app).run;
                    run.tasks = tasks;
                    run.error.clear();
                },
            )
        })
        .collect();
    grid.push(parts::pick_card(
        t,
        "from commits",
        "From my commits →",
        "Turn a past fix of yours into a task",
        false,
        true,
        |app, _| app.go(Route::Compare(CompareTab::Replay)),
    ));
    grid.push(parts::pick_card(
        t,
        "new set",
        "New task set →",
        "From a description, a session or a file",
        false,
        true,
        |app, _| {
            of(app).sets.creating = Some(0);
            app.go(Route::Compare(CompareTab::Sets));
        },
    ));
    let mut out = vec![parts::pick_grid(grid)];
    if hidden > 0 {
        out.push(parts::link(
            t,
            "all sets",
            format!("Show {hidden} more"),
            |app, _| of(app).run.all_sets = true,
        ));
    }
    out
}

fn models(app: &App, t: &Theme, run: &RunState, facts: &Facts) -> Vec<El> {
    let mut out = Vec::new();
    if facts.looking {
        out.push(
            note(
                t,
                if facts.harnesses.is_empty() {
                    "Looking for coding agents on this computer…"
                } else {
                    "Looking for more agents…"
                },
            )
            .key("looking"),
        );
    }
    if !facts.harnesses.is_empty() {
        let names = facts
            .harnesses
            .iter()
            .map(|h| &*h.name)
            .collect::<Vec<_>>()
            .join(", ");
        out.push(
            note(
                t,
                format!("Found {names}. They run as you use them, with your own login."),
            )
            .key("found"),
        );
    }
    if let Some(error) = &facts.harnesses_error {
        out.push(widgets::failed(t, error, "/api/arena/harnesses").key("no agents"));
    }
    if !facts.any_provider() {
        if facts.harnesses_error.is_none() && facts.providers.is_some() && !facts.looking {
            out.push(connect(t, run));
        }
        return out;
    }
    let chips = facts.picked.iter().map(|id| {
        let kind = if logic::harness_of(id).is_some() {
            ""
        } else if id == "auto" {
            "Nexus router, API"
        } else {
            "API"
        };
        let name = logic::short_model(id);
        let gone = id.clone();
        row()
            .key(format!("chip {id}"))
            .h(28.0)
            .pl(11.0)
            .pr(4.0)
            .gap(6.0)
            .center_y()
            .max_w_full()
            .radius(14.0)
            .fill(t.accent_soft)
            .border(1.0, t.accent.alpha(0.5))
            .help(id.clone())
            .child(
                text(name.clone())
                    .font(size::SMALL.mono())
                    .color(t.text)
                    .truncate()
                    .shrink(),
            )
            .children((!kind.is_empty()).then(|| text(kind).font(size::CAPTION).color(t.muted)))
            .child(
                el().key("remove")
                    .role("button")
                    .label(format!("Remove {name}"))
                    .focusable(true)
                    .size(20.0, 20.0)
                    .center()
                    .radius(10.0)
                    .hover(t.text.alpha(0.12))
                    .on_press(move |app: &mut App, _: &mut rune::Tx| {
                        state::toggle_model(app, &gone)
                    })
                    .child(icons::icon(&icons::CLOSE, 12.0, t.text_2)),
            )
    });
    let label = if run.picking {
        "Done"
    } else {
        "+ Add agent or model"
    };
    out.push(
        row()
            .key("chips")
            .w_full()
            .flex_wrap()
            .center_y()
            .gap(6.0)
            .children(chips)
            .child(
                widgets::button(t, "pick models", label, Look::Plain, |app, _| {
                    let run = &mut of(app).run;
                    run.picking = !run.picking;
                    run.search = rune::TextEdit::default();
                })
                .expanded(run.picking),
            ),
    );
    if run.picking {
        out.push(picker(app, t, run, facts));
    }
    out
}

/// Agents first: that is how models are used. Plain API models come after.
fn picker(_app: &App, t: &Theme, run: &RunState, facts: &Facts) -> El {
    let query = run.search.text.trim().to_lowercase();
    let found: Vec<_> = facts
        .pool
        .iter()
        .filter(|c| logic::matches(c, &query))
        .collect();
    let search = parts::input(
        t,
        "Search models",
        "Search, or paste a model id",
        &run.search,
        |c| &mut c.run.search,
    )
    .on_submit(|app: &mut App, _| state::add_typed_model(app))
    .build(&t.kit);
    let mut groups: Vec<(String, &str, Vec<_>)> = facts
        .harnesses
        .iter()
        .map(|h| {
            (
                h.name.clone(),
                "",
                found
                    .iter()
                    .filter(|c| logic::harness_of(&c.id).is_some_and(|x| x.0 == h.id))
                    .collect(),
            )
        })
        .collect();
    groups.push((
        "Models without an agent".into(),
        "One answer from the API, no tools",
        found
            .iter()
            .filter(|c| logic::harness_of(&c.id).is_none())
            .collect(),
    ));
    let lists = groups
        .into_iter()
        .filter(|g| !g.2.is_empty())
        .map(|(name, hint, all)| {
            let shown: Vec<_> = all
                .iter()
                .enumerate()
                .filter(|(i, c)| {
                    if query.is_empty() {
                        *i < 5 || facts.picked.contains(&c.id)
                    } else {
                        *i < 40
                    }
                })
                .map(|c| c.1)
                .collect();
            let more = all.len() - shown.len();
            col()
                .key(name.clone())
                .w_full()
                .gap(6.0)
                .child(
                    row()
                        .flex_wrap()
                        .gap(8.0)
                        .child(widgets::strong(t, name))
                        .child(note(t, hint)),
                )
                .children(shown.into_iter().map(|c| {
                    let id = c.id.clone();
                    row()
                        .key(c.id.clone())
                        .w_full()
                        .center_y()
                        .gap(10.0)
                        .help(c.id.clone())
                        .child(
                            parts::check(
                                t,
                                "pick",
                                logic::bare_model(&c.id),
                                facts.picked.contains(&c.id),
                                move |app| state::toggle_model(app, &id),
                            )
                            .shrink(),
                        )
                        .child(widgets::muted(t, &*c.hint))
                }))
                .children((more > 0).then(|| note(t, format!("{more} more. Type to find them."))))
        });
    let none = found.is_empty().then(|| note(t,
        "Nothing matches. Press Enter to add this exact id: claude-code:model or codex:model for an agent, accounts/fireworks/models/… for Fireworks, or provider/model for OpenRouter."));
    col()
        .key("picker")
        .w_full()
        .max_w(520.0)
        .gap(10.0)
        .transition(px_ui::motion::row())
        .child(search)
        .child(
            col()
                .w_full()
                .max_h(320.0)
                .scroll(rune::ScrollSpec {
                    stick_bottom: false,
                })
                .radius(11.0)
                .fill(t.surface)
                .border(1.0, t.border)
                .child(
                    col()
                        .w_full()
                        .padding(13.0)
                        .gap(14.0)
                        .children(lists)
                        .children(none),
                ),
        )
}

/// No agent and no provider: how to get one.
fn connect(t: &Theme, run: &RunState) -> El {
    let key = TextInput::new(&run.key)
        .label("Fireworks API key")
        .placeholder("fw_…")
        .width(None)
        .secure()
        .on_edit(|app: &mut App| &mut of(app).run.key)
        .on_submit(|app: &mut App, _| state::connect_fireworks(app))
        .build(&t.kit);
    let ready = !run.key_busy && !run.key.text.trim().is_empty();
    widgets::card(t).max_w(640.0)
        .child(widgets::strong(t, "No coding agent was found."))
        .child(widgets::body(t, "Install one, such as Claude Code or OpenCode, or paste a Fireworks API key to test models directly. It stays on this computer, in the Palinex config file."))
        .child(row().w_full().center_y().gap(8.0).child(el().grow(1.0).w(0.0).child(key))
            .child(parts::button_if(t, ready, "connect", if run.key_busy { "Checking…" } else { "Connect" }, Look::Main, |app, _| state::connect_fireworks(app))))
        .children((!run.key_error.is_empty()).then(|| message(t.bad, t, &*run.key_error)))
        .child(note(t, "For Claude, GPT and Gemini, add an OpenRouter key instead. Below is a recorded example of a result."))
        .child(parts::link(t, "openrouter", "Add an OpenRouter key", |app, _| app.go(Route::Settings)))
}

fn context_file(app: &App, state: &Compare, t: &Theme, layer: &mut Vec<El>) -> Vec<El> {
    let files = state::artifacts(app);
    if files.is_empty() {
        return vec![note(
            t,
            "There is no context file yet. Open a project, then Context files, to create one.",
        )];
    }
    let options: Vec<_> = files
        .iter()
        .map(|a| {
            (
                a.id.to_string(),
                format!(
                    "{} (~{} tokens)",
                    a.title,
                    fmt::number(a.token_estimate as f64)
                ),
            )
        })
        .collect();
    let current = state::chosen_artifact(app, &state.run)
        .unwrap_or(0)
        .to_string();
    vec![float::select(
        t,
        "context file",
        "Context file to test",
        &options,
        &current,
        state.list == Some(List::ContextFile),
        opens(List::ContextFile),
        |app, id, _| of(app).run.artifact = id.parse().ok(),
        layer,
    )]
}

/// For `float::select`: at most one list is open.
pub fn opens(list: List) -> impl Fn(&mut App, bool) + Clone + 'static {
    move |app, open| of(app).list = open.then_some(list)
}

fn go(app: &App, t: &Theme, run: &RunState, facts: &Facts) -> Vec<El> {
    let running = state::running_run(app, run).is_some();
    let busy = state::is_busy(app, run);
    let label = match run.step {
        Step::Preparing => "Preparing tasks…",
        Step::Starting => "Starting…",
        Step::Idle if busy => "Running…",
        Step::Idle => "Run test",
    };
    let ready = !busy
        && !facts.scanning
        && facts.any_provider()
        && !facts.picked.is_empty()
        && facts.benches.is_some()
        && (!run.context || state::chosen_artifact(app, run).is_some());
    let summary = if facts.providers.is_none() {
        String::new()
    } else {
        let tasks = logic::PRESETS
            .iter()
            .find(|p| p.0 == run.tasks)
            .map(|p| p.3)
            .or_else(|| logic::set_of(run.tasks, facts.benches()).map(|b| b.task_count))
            .unwrap_or(0);
        logic::run_summary(&logic::Plan {
            scanning: facts.scanning,
            looking: facts.looking,
            any_provider: facts.any_provider(),
            tasks,
            models: facts.picked.len(),
            attempts: run.attempts.as_i64().unwrap_or(1),
            context: run.context,
            limit: run.limit.value(),
        })
    };
    let buttons = row()
        .w_full()
        .flex_wrap()
        .center_y()
        .gap(10.0)
        .child(parts::button_if(
            t,
            ready,
            "run test",
            label,
            Look::Main,
            |app, _| state::start_test(app),
        ))
        .children(running.then(|| {
            parts::button_if(
                t,
                !run.stopping,
                "stop",
                if run.stopping { "Stopping…" } else { "Stop" },
                Look::Plain,
                |app, _| state::cancel_run(app),
            )
        }))
        .child(note(t, summary).shrink());
    let mut out = vec![buttons];
    if !run.error.is_empty() {
        out.push(message(t.bad, t, &*run.error));
    }
    let allowed = state::allowed(app);
    out.push(parts::disclosure(
        t,
        "advanced",
        "Advanced settings",
        run.advanced,
        |app| {
            let r = &mut of(app).run;
            r.advanced = !r.advanced;
        },
        || {
            let cell = |e: El| e.grow(1.0).flex_basis(170.0);
            let mut grid = vec![
                parts::field(
                    t,
                    "Attempts per task",
                    parts::number(t, "Attempts per task", 1.0..=5.0, 1.0, &run.attempts, |c| {
                        &mut c.run.attempts
                    }),
                    "More attempts give a more reliable result.",
                ),
                parts::field(
                    t,
                    "Stop at this cost ($)",
                    parts::number(
                        t,
                        "Stop at this cost in dollars",
                        0.0..=100000.0,
                        0.25,
                        &run.limit,
                        |c| &mut c.run.limit,
                    ),
                    "Estimated before each request.",
                ),
                parts::field(
                    t,
                    "Longest answer (tokens)",
                    parts::number(
                        t,
                        "Longest answer in tokens",
                        64.0..=32768.0,
                        1.0,
                        &run.longest,
                        |c| &mut c.run.longest,
                    ),
                    "Longer answers are cut off.",
                ),
                parts::field(
                    t,
                    "Requests at once",
                    parts::number(t, "Requests at once", 1.0..=8.0, 1.0, &run.at_once, |c| {
                        &mut c.run.at_once
                    }),
                    "",
                ),
            ];
            if !run.context {
                grid.push(parts::field(
                    t,
                    "How the model works",
                    widgets::segmented(
                        t,
                        "how",
                        &["One answer", "As an agent"],
                        usize::from(run.agentic),
                        |app, i, _| of(app).run.agentic = i == 1,
                    ),
                    "",
                ));
                if run.agentic {
                    grid.push(parts::field(
                        t,
                        "Max turns",
                        parts::number(t, "Max turns", 1.0..=20.0, 1.0, &run.turns, |c| {
                            &mut c.run.turns
                        }),
                        "",
                    ));
                }
            }
            col()
                .w_full()
                .gap(14.0)
                .child(
                    row()
                        .w_full()
                        .flex_wrap()
                        .items_start()
                        .gap(14.0)
                        .children(grid.into_iter().map(cell)),
                )
                .child(parts::check(
                    t,
                    "allow",
                    "Allow tests to run model-written code on this computer",
                    allowed,
                    |app| {
                        let on = !state::allowed(app);
                        state::set_allowed(app, on);
                    },
                ))
                .children((!run.context).then(|| {
                    parts::check(
                        t,
                        "drafts",
                        "Also run tasks that did not pass their own check",
                        run.drafts,
                        |app| {
                            let r = &mut of(app).run;
                            r.drafts = !r.drafts;
                        },
                    )
                }))
        },
    ));
    out
}

fn ab_result(app: &App, state: &Compare, t: &Theme, layer: &mut Vec<El>) -> Vec<El> {
    let answer = app.query::<Vec<AbRow>>("/api/arena/ab-runs");
    let Some(id) = state::shown_ab(app, &state.run) else {
        return answer
            .first_load()
            .then(|| widgets::card_loading(t, 200.0))
            .into_iter()
            .collect();
    };
    let rows = answer.data.unwrap_or_default();
    let options: Vec<_> = rows
        .iter()
        .map(|r| {
            let name = if r.artifact_title.is_empty() {
                "Context"
            } else {
                &*r.artifact_title
            };
            (
                r.id.to_string(),
                format!("#{} · {name} ({})", r.id, r.status),
            )
        })
        .collect();
    let list = float::select(
        t,
        "earlier tests",
        "Saved Context A/B run",
        &options,
        &id.to_string(),
        state.list == Some(List::EarlierTests),
        opens(List::EarlierTests),
        |app, id, _| of(app).run.open_ab = id.parse().ok(),
        layer,
    );
    vec![
        parts::field(t, "Earlier tests", list, ""),
        result::ab(app, t, id),
    ]
}

/// The question before anything starts programs on this computer.
pub fn exec_question(app: &App, state: &Compare, t: &Theme) -> Vec<El> {
    let Some(then) = state.ask else {
        return Vec::new();
    };
    let agents = then == Then::Test
        && Facts::of(app, &state.run)
            .picked
            .iter()
            .any(|m| logic::harness_of(m).is_some());
    let (title, about) = if agents {
        (
            "Let coding agents work on this computer?",
            "Palinex starts your coding agents without asking about each step. Then it runs their code against unit tests.",
        )
    } else {
        (
            "Run model-written code on this computer?",
            "To check the answers, Palinex runs the code that the models write against unit tests.",
        )
    };
    let mut points = Vec::new();
    if agents {
        points.push("Each agent starts in a temporary folder. It can write files and run the test program there, but your other files are not locked away from it.");
        points.push("Agents use your own login. A test counts toward your subscription limits or your API bill.");
    }
    points.push("Tests run in a temporary folder, with a time limit and a reduced set of environment variables.");
    points.push("It is not a security sandbox. The code has the same rights as you.");
    points.push("Palinex remembers your choice. You can change it in Advanced settings.");
    let list = col()
        .w_full()
        .gap(7.0)
        .children(points.into_iter().map(|p| parts::bullet(t, p)));
    float::confirm(
        t,
        "exec",
        title,
        vec![widgets::body(t, about), list],
        ("Allow and run", Look::Main),
        false,
        |app, _| state::allow_and_go(app),
        |app, _| of(app).ask = None,
    )
}
