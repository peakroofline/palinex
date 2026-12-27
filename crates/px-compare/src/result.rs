//! The result of a run: live squares, who won, the table, and each answer.

use std::rc::Rc;

use px_ui::theme::{digits, size};
use px_ui::widgets;
use px_ui::{App, Screen, Theme, float, fmt};
use rune::{Align, Color, El, col, el, row, text};
use serde_json::Value;

use crate::data::{AbDetail, Answer, BenchDetail, Cell, RunDetail, RunRow};
use crate::logic::{self, Figure, Square, small_usd};
use crate::parts::{
    self, Column, code, facts, figure, free_col, message, note, number_col, word_col,
};
use crate::state::{self, RunState, of};

/// The result part of the Run tab and of Past runs. `example`: show the
/// recorded example when there is no run yet.
pub fn section(app: &App, run: &RunState, t: &Theme, example: bool) -> El {
    if let Some(detail) = &run.by_hand {
        return detail_view(app, run, t, detail, None);
    }
    let runs = app.query::<Vec<RunRow>>("/api/arena/runs");
    let id = state::shown_run(app, run);
    let path = match id {
        Some(id) => state::run_path(id),
        None if runs.first_load() => return widgets::card_loading(t, 420.0),
        None => match &runs.error {
            Some(error) => return widgets::failed(t, error, "/api/arena/runs"),
            None if example => "/example-run.json".into(),
            None => return el(),
        },
    };
    let answer = app.query::<RunDetail>(&path);
    match (&answer.data, &answer.error) {
        (Some(detail), _) => detail_view(app, run, t, detail, Some(path)),
        (None, Some(error)) => widgets::failed(t, error, path),
        _ => widgets::card_loading(t, 420.0),
    }
}

fn detail_view(
    app: &App,
    state: &RunState,
    t: &Theme,
    detail: &Rc<RunDetail>,
    path: Option<String>,
) -> El {
    let run = &detail.run;
    let live = detail.is_running();
    let name = app
        .query::<Vec<crate::data::Bench>>("/api/benchmarks")
        .data
        .and_then(|b| {
            b.iter()
                .find(|b| b.id == run.benchmark_id)
                .map(|b| logic::heading_text(&b.name))
        });
    let title = match name {
        _ if detail.example => "Recorded example: five coding agents, six hard tasks".into(),
        Some(name) => format!("Result: {name}"),
        None => format!("Result of run #{}", run.id),
    };
    let mut meta = vec![
        fmt::count(run.completed_requests, "answer"),
        small_usd(run.estimated_cost_usd),
        fmt::count(run.attempts_per_task.max(1), "attempt") + " per task",
    ];
    if run.id != 0 {
        meta.extend([format!("run #{}", run.id), fmt::short_date(&run.created_at)]);
    }
    let mut out = col().key("result").w_full().gap(13.0).child(
        row()
            .w_full()
            .flex_wrap()
            .center_y()
            .gap(9.0)
            .child(widgets::heading(t, title).wrap().shrink())
            .children((!detail.example).then(|| {
                widgets::pill(
                    logic::status_label(&run.status).to_string(),
                    parts::state_color(t, &run.status),
                )
            }))
            .child(note(t, meta.join(" · "))),
    );
    if detail.example {
        out = out.child(note(t, "These are real results that we recorded on December 21, 2026. They are not from your computer. Run a test to replace them with your own."));
    }
    if live {
        let share = (detail.progress_percent / 100.0).clamp(0.0, 1.0) as f32;
        out = out
            .child(
                row()
                    .w_full()
                    .center_y()
                    .gap(12.0)
                    .child(
                        el().grow(1.0)
                            .h(6.0)
                            .radius(3.0)
                            .fill(t.text.alpha(0.08))
                            .role("progressbar")
                            .label("Test progress")
                            .child(el().w_frac(share).h(6.0).radius(3.0).fill(t.accent)),
                    )
                    .child(figure(
                        t,
                        format!("{} of {} done", run.completed_requests, run.total_requests),
                    )),
            )
            .child(race(t, detail));
    } else {
        let v = &detail.verdict;
        if !v.headline.is_empty() {
            out = out.child(
                col()
                    .key("verdict")
                    .w_full()
                    .role("status")
                    .gap(5.0)
                    .padding(16.0)
                    .radius(13.0)
                    .fill(t.good.alpha(0.08))
                    .border(1.0, t.good.alpha(0.32))
                    .child(
                        text(&*v.headline)
                            .font(size::TITLE.lh(26.0))
                            .color(t.text)
                            .wrap(),
                    )
                    .children((!v.detail.is_empty()).then(|| widgets::body(t, &*v.detail)))
                    .children((!v.note.is_empty()).then(|| note(t, &*v.note))),
            );
        }
        out = out
            .children(value_chart(t, detail))
            .child(summary_table(t, detail));
    }
    if !detail.tasks.is_empty() {
        let label = if detail.example {
            "Result of each task"
        } else {
            "Result of each task (select a cell to read the answer)"
        };
        out = out.child(parts::disclosure(
            t,
            "each task",
            label,
            state.each_task,
            |app| {
                let r = &mut of(app).run;
                r.each_task = !r.each_task;
            },
            || matrix(t, detail),
        ));
    }
    match path {
        // Ask again while it runs. The timer ends with the run or the page.
        Some(path) if live => out.child(
            el().key(format!("watch {path}"))
                .on_mount(move |app: &mut App, _| state::watch(app, path.clone())),
        ),
        _ => out,
    }
}

fn race(t: &Theme, detail: &RunDetail) -> El {
    let square = |s: &Square| {
        let e = el()
            .grow(1.0)
            .flex_basis(0.0)
            .max_w(44.0)
            .h(22.0)
            .radius(4.0);
        match s {
            Square::Pending => e.fill(t.text.alpha(0.07)),
            Square::Running => e.fill(t.accent.alpha(0.42)),
            Square::Passed => e.fill(t.good),
            // Failed differs in shape too, not only in colour.
            Square::Failed => e
                .fill(t.bad.alpha(0.55))
                .center()
                .child(text("✗").font(size::CAPTION).color(t.text)),
        }
    };
    widgets::card(t)
        .padding(15.0)
        .gap(9.0)
        .child(note(
            t,
            "Live. A square is one answer, checked as soon as it arrives.",
        ))
        .children(detail.lanes.iter().map(|lane| {
            row()
                .key(lane.model.clone())
                .w_full()
                .center_y()
                .gap(10.0)
                .min_h(30.0)
                .help(lane.model.clone())
                .child(
                    parts::mono(t, logic::short_model(&lane.model))
                        .truncate()
                        .w(140.0),
                )
                .child(
                    row()
                        .grow(1.0)
                        .w(0.0)
                        .gap(3.0)
                        .children(lane.squares.iter().map(square))
                        .a11y_hidden(),
                )
                .child(
                    figure(t, format!("{} passed", lane.passed))
                        .align(Align::End)
                        .w(62.0),
                )
                .child(
                    figure(
                        t,
                        if lane.cost > 0.0 {
                            small_usd(lane.cost)
                        } else {
                            String::new()
                        },
                    )
                    .align(Align::End)
                    .w(54.0),
                )
        }))
}

const PLOT: f32 = 205.0;

/// Cost against quality. Neutral dots, and one colour for the winner.
fn value_chart(t: &Theme, detail: &RunDetail) -> Option<El> {
    let rows: Vec<_> = detail
        .summary
        .iter()
        .filter_map(|m| Some((m, m.cost.value.filter(|c| *c > 0.0)?, m.rate.value? * 100.0)))
        .collect();
    if rows.len() < 3 {
        return None;
    }
    let logs = || rows.iter().map(|r| r.1.ln());
    let left = logs().fold(f64::INFINITY, f64::min) - 2f64.ln();
    let wide = logs().fold(f64::NEG_INFINITY, f64::max) + 2.5f64.ln() - left;
    let low = rows.iter().map(|r| r.2).fold(100.0, f64::min);
    let bottom = (((low - 12.0) / 20.0).floor() * 20.0).max(0.0);
    let at = |cost: f64, rate: f64| {
        (
            ((cost.ln() - left) / wide) as f32,
            ((112.0 - rate) / (112.0 - bottom)) as f32,
        )
    };
    let label = |s: String| text(s).font(digits(size::CAPTION)).color(t.muted);
    let mut plot = el().grow(1.0).w(0.0).h(PLOT);
    let mut axis = el().w(38.0).h(PLOT);
    let mut percent = bottom;
    while percent <= 100.0 {
        let y = at(1.0, percent).1;
        plot = plot.child(el().absolute_frac(0.0, y).w_full().h(1.0).fill(t.grid));
        axis = axis.child(
            el().absolute_frac(0.0, y).w_full().h(0.0).child(
                row()
                    .absolute(0.0, -8.0)
                    .w(30.0)
                    .justify_end()
                    .child(label(format!("{percent:.0}%"))),
            ),
        );
        percent += 20.0;
    }
    let mut ticks = el().grow(1.0).w(0.0).h(18.0);
    for power in -6..6 {
        let value = 10f64.powi(power);
        let x = at(value, 0.0).0;
        if !(0.03..=0.97).contains(&x) {
            continue;
        }
        plot = plot.child(el().absolute_frac(x, 0.0).w(1.0).h(PLOT).fill(t.grid));
        ticks = ticks.child(
            el().absolute_frac(x, 0.0).w(0.0).child(
                row()
                    .absolute(-40.0, 2.0)
                    .w(80.0)
                    .justify_center()
                    .child(label(format!("${value}"))),
            ),
        );
    }
    // Give each name the first side where it covers no dot and no other name.
    // The width is a guess on the small side, so names can only get more room.
    let dots: Vec<(f32, f32)> = rows
        .iter()
        .map(|r| at(r.1, r.2))
        .map(|(x, y)| (x * 480.0, y * PLOT))
        .collect();
    let mut taken: Vec<[f32; 4]> = dots
        .iter()
        .map(|(x, y)| [x - 9.0, y - 9.0, x + 9.0, y + 9.0])
        .collect();
    for ((m, cost, rate), (dx, dy)) in rows.iter().zip(&dots) {
        let name = logic::short_model(&m.model);
        let half = name.chars().count() as f32 * 3.4;
        // Offsets from the dot: left, top, right, bottom.
        let sides = [
            [-half, -27.0, half, -10.0],
            [-half, 10.0, half, 27.0],
            [-half, 27.0, half, 44.0],
            [10.0, -8.0, 12.0 + 2.0 * half, 8.0],
            [-12.0 - 2.0 * half, -8.0, -10.0, 8.0],
        ];
        let placed = |s: &[f32; 4]| [dx + s[0], dy + s[1], dx + s[2], dy + s[3]];
        let free = |s: &&[f32; 4]| {
            let b = placed(s);
            !taken
                .iter()
                .any(|o| b[0] < o[2] && o[0] < b[2] && b[1] < o[3] && o[1] < b[3])
        };
        let side = *sides.iter().find(free).unwrap_or(&sides[0]);
        taken.push(placed(&side));
        let won = m.model == detail.verdict.pick;
        let place = row()
            .absolute(side[0] - 20.0, side[1])
            .w(side[2] - side[0] + 40.0);
        let place = if side[0] == 10.0 {
            place.pl(20.0)
        } else if side[2] == -10.0 {
            place.justify_end().pr(20.0)
        } else {
            place.justify_center()
        };
        let seconds = fmt::or_dash(m.seconds.value, |s| format!("{s:.1} s"));
        let (x, y) = at(*cost, *rate);
        plot = plot.child(
            el().key(m.model.clone())
                .absolute_frac(x, y)
                .size(0.0, 0.0)
                .child(
                    place.child(text(name.clone()).font(size::CAPTION).color(if won {
                        t.text
                    } else {
                        t.muted
                    })),
                )
                .child(
                    el().absolute(-6.5, -6.5)
                        .size(13.0, 13.0)
                        .radius(6.5)
                        .fill(if won { t.good } else { t.muted })
                        .border(2.0, t.bg)
                        .help(format!(
                            "{name}: {} of {} passed · {} · {seconds}",
                            m.passed,
                            m.runs,
                            small_usd(*cost)
                        )),
                ),
        );
    }
    Some(col().key("value chart").w_full().gap(8.0)
        .child(row().flex_wrap().gap(6.0).child(widgets::strong(t, "Cost against quality.")).child(note(t, "Up and to the left is better.")))
        .child(col().w_full().role("img").label("Scatter chart of cost and share of passed tasks for each model. The table below has the same numbers.")
            .child(row().w_full().child(axis).child(plot))
            .child(row().w_full().child(el().w(38.0)).child(ticks))
            .child(row().w_full().justify_center().pt(4.0).child(label("Cost of the whole test (log scale)".into())))))
}

fn meter(t: &Theme, value: String, f: &Figure, warning: Option<String>) -> El {
    let color = if f.best { t.good } else { t.muted };
    col()
        .w_full()
        .gap(3.0)
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.0)
                .child(
                    text(value)
                        .font(digits(if f.best {
                            rune::TextStyle {
                                weight: 600.0,
                                ..size::SMALL
                            }
                        } else {
                            size::SMALL
                        }))
                        .color(if f.best { t.good } else { t.text })
                        .w(56.0),
                )
                .child(
                    el().grow(1.0)
                        .w(0.0)
                        .max_w(90.0)
                        .h(4.0)
                        .radius(2.0)
                        .fill(t.text.alpha(0.08))
                        .child(
                            el().w_frac(f.share.clamp(0.0, 1.0))
                                .min_w(if f.share > 0.0 { 2.0 } else { 0.0 })
                                .h(4.0)
                                .radius(2.0)
                                .fill(color),
                        ),
                ),
        )
        .children(warning.map(|w| text(w).font(size::CAPTION).color(t.warn).wrap()))
}

fn summary_table(t: &Theme, detail: &RunDetail) -> El {
    const COLUMNS: [Column; 5] = [
        free_col("Model", 2.0, 130.0),
        free_col("Passed", 1.4, 105.0),
        free_col("Cost", 1.4, 105.0),
        free_col("Typical time", 1.4, 105.0),
        free_col("Answered by", 1.0, 90.0),
    ];
    let last = detail.summary.len().saturating_sub(1);
    parts::table(
        t,
        "summary",
        &COLUMNS,
        detail.summary.iter().enumerate().map(|(i, m)| {
            let or_dash = |s: String| if m.runs > 0 { s } else { "—".into() };
            let served = if !m.served.is_empty() {
                &*m.served
            } else if m.runs > 0 {
                "itself"
            } else {
                "—"
            };
            parts::line(
                t,
                i == last,
                parts::cells(
                    &COLUMNS,
                    [
                        parts::mono(t, logic::short_model(&m.model))
                            .color(t.text)
                            .wrap()
                            .help(m.model.clone())
                            .shrink(),
                        meter(
                            t,
                            or_dash(format!("{} / {}", m.passed, m.runs)),
                            &m.rate,
                            (m.errors > 0).then(|| format!("{} missing or cut off", m.errors)),
                        ),
                        meter(t, fmt::or_dash(m.cost.value, small_usd), &m.cost, None),
                        meter(
                            t,
                            fmt::or_dash(m.seconds.value, |s| format!("{s:.1} s")),
                            &m.seconds,
                            None,
                        ),
                        note(t, served.to_string()).shrink(),
                    ],
                ),
            )
        }),
    )
}

/// Sign, colour and state in words of one cell.
fn cell_look(t: &Theme, cell: Option<&Cell>) -> (String, Color, &'static str) {
    let Some(c) = cell else {
        return ("…".into(), t.muted, "pending");
    };
    let (sign, color, state) = if c.running > 0 {
        return ("…".into(), t.accent, "running");
    } else if c.passed > 0 && c.passed < c.attempts {
        ("✓", t.warn, "mixed")
    } else if c.passed > 0 {
        ("✓", t.good, "passed")
    } else if c.attempts == 0 {
        ("…", t.muted, "pending")
    } else {
        ("✗", t.bad, "failed")
    };
    (
        if c.attempts > 1 {
            format!("{}/{}", c.passed, c.attempts)
        } else {
            sign.into()
        },
        color,
        state,
    )
}

fn matrix(t: &Theme, detail: &RunDetail) -> El {
    let models = &detail.run.models;
    let wide = 92.0;
    let least = 200.0 + models.len() as f32 * (wide + 8.0) + 28.0;
    let head = row()
        .w_full()
        .center_y()
        .gap(8.0)
        .px(14.0)
        .py(8.0)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(
            text("Task")
                .font(size::CAPTION)
                .color(t.muted)
                .grow(1.0)
                .w(0.0)
                .min_w(200.0),
        )
        .children(models.iter().map(|m| {
            text(logic::short_model(m))
                .font(size::CAPTION)
                .color(t.muted)
                .wrap()
                .max_lines(2)
                .align(Align::Center)
                .w(wide)
                .help(m.clone())
        }));
    let last = detail.tasks.len().saturating_sub(1);
    let rows = detail
        .tasks
        .iter()
        .zip(&detail.cells)
        .enumerate()
        .map(|(i, (task, cells))| {
            let about = [&*task.category, &*task.difficulty]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" · ")
                .replace('_', " ");
            let line = row()
                .key(task.id.to_string())
                .w_full()
                .center_y()
                .gap(8.0)
                .px(14.0)
                .child(
                    col()
                        .grow(1.0)
                        .w(0.0)
                        .min_w(200.0)
                        .gap(2.0)
                        .child(text(&*task.title).font(size::SMALL).color(t.text).wrap())
                        .children(
                            (!about.is_empty())
                                .then(|| text(about).font(size::CAPTION).color(t.muted)),
                        ),
                )
                .children(cells.iter().zip(models).map(|(cell, model)| {
                    let (sign, color, state) = cell_look(t, cell.as_ref());
                    let mut about = format!("{model}: {state}");
                    if let Some(c) = cell {
                        about += &format!(
                            " · {}, {} passed",
                            fmt::count(c.attempts, "attempt"),
                            c.passed
                        );
                        if let Some(ms) = c.median_latency_ms {
                            about += &format!(" · median {ms:.0} ms");
                        }
                        if c.cost_usd > 0.0 {
                            about += &format!(" · {}", fmt::usd(c.cost_usd));
                        }
                    } else {
                        about = format!("{model}: not started");
                    }
                    let at = (task.id, model.clone());
                    let face = el()
                        .key(model.clone())
                        .size(52.0, 28.0)
                        .center()
                        .radius(7.0)
                        .fill(color.alpha(0.10))
                        .border(1.0, color.alpha(0.35))
                        .help(about.clone())
                        .child(text(sign).font(digits(size::SMALL)).color(color));
                    let face = if detail.example {
                        face
                    } else {
                        face.role("button")
                            .label(about)
                            .focusable(true)
                            .hover(t.text.alpha(0.07))
                            .press_scale(0.95)
                            .on_press(move |app: &mut App, _: &mut rune::Tx| {
                                of(app).run.cell = Some(at.clone())
                            })
                    };
                    el().w(wide).center().child(face)
                }));
            parts::line(t, i == last, line)
        });
    row()
        .w_full()
        .scroll_x()
        .radius(12.0)
        .fill(t.surface)
        .border(1.0, t.border)
        .child(col().grow(1.0).min_w(least).child(head).children(rows))
}

// ---- The drawer with the answers of one model to one task ----

pub fn drawer(app: &App, run: &RunState, t: &Theme) -> Vec<El> {
    let Some((task, model)) = &run.cell else {
        return Vec::new();
    };
    let detail = run.by_hand.clone().or_else(|| {
        app.query::<RunDetail>(&state::run_path(state::shown_run(app, run)?))
            .data
    });
    let Some(detail) = detail else {
        return Vec::new();
    };
    let mut answers: Vec<&Answer> = detail
        .results
        .iter()
        .filter(|r| r.task_id == *task && r.model == *model)
        .collect();
    answers.sort_by_key(|r| -r.attempt);
    let title = detail
        .tasks
        .iter()
        .find(|x| x.id == *task)
        .map_or("Task result".into(), |x| logic::heading_text(&x.title));
    let set = app
        .query::<BenchDetail>(&state::bench_path(detail.run.benchmark_id))
        .data;
    let prompt = set
        .and_then(|s| s.tasks.iter().find(|x| x.id == *task).map(prompt_of))
        .unwrap_or_else(|| "Prompt not available (benchmark detail could not be loaded).".into());
    let scope = format!("{model} · {}", fmt::count(answers.len() as i64, "attempt"));
    let body = if answers.is_empty() {
        vec![note(t, "No results recorded for this task and model yet.")]
    } else {
        answers
            .into_iter()
            .map(|a| answer_view(t, a, &prompt))
            .collect()
    };
    float::drawer(
        t,
        "task result",
        "Task result",
        &title,
        Some(scope),
        body,
        |app, _| of(app).run.cell = None,
    )
}

fn prompt_of(task: &crate::data::Task) -> String {
    let mut parts = vec![task.prompt.clone()];
    if !task.starter_code.trim().is_empty() {
        parts.push(format!("Starter code:\n```\n{}\n```", task.starter_code));
    }
    let rules = logic::constraints(task);
    if !rules.is_empty() {
        parts.push(format!(
            "Constraints:\n{}",
            rules
                .iter()
                .map(|r| format!("- {r}"))
                .collect::<Vec<_>>()
                .join("\n")
        ));
    }
    parts.join("\n\n")
}

fn answer_view(t: &Theme, a: &Answer, prompt: &str) -> El {
    let named = |name: &str, body: &str| {
        col()
            .w_full()
            .gap(6.0)
            .child(widgets::strong(t, name))
            .child(code(t, body))
    };
    let mut out = col().key(a.id.to_string()).w_full().gap(14.0).child(facts(
        t,
        [
            widgets::pill(&*a.status, parts::state_color(t, &a.status)),
            figure(t, format!("attempt {}", a.attempt)),
            figure(t, format!("{} ms", fmt::number(a.latency_ms))),
            figure(t, fmt::usd(a.cost_usd)),
            figure(
                t,
                format!(
                    "{} in / {} out tokens",
                    fmt::number(a.input_tokens as f64),
                    fmt::number(a.output_tokens as f64)
                ),
            ),
        ],
    ));
    if !a.error_message.is_empty() {
        out = out.child(message(t.bad, t, &*a.error_message));
    }
    out = out.child(named("Prompt", prompt)).child(named(
        "Response",
        if a.response_text.is_empty() {
            "(no response text)"
        } else {
            &a.response_text
        },
    ));
    let output = &a.verifier_output_json.0;
    if let Some(d) = output.get("details").filter(|d| d.is_object()) {
        let trace = d.get("tool_trace").and_then(Value::as_array);
        if trace.is_some() || d.get("patch_applied").is_some() {
            out = out.child(proof(t, output, d, trace));
        }
    }
    out.child(named(
        "Verifier output",
        &serde_json::to_string_pretty(output).unwrap_or_default(),
    ))
}

/// How the answer was tested: the steps of an agent, or a patch.
fn proof(t: &Theme, output: &Value, d: &Value, trace: Option<&Vec<Value>>) -> El {
    let yes = |v: &Value, name: &str| v.get(name).and_then(Value::as_bool).unwrap_or(false);
    let word = |name: &str| d.get(name).and_then(Value::as_str).unwrap_or("");
    let count = |name: &str| d.get(name).and_then(Value::as_i64).unwrap_or(0);
    let exit = format!(
        "exit {}",
        d.get("exit_code")
            .and_then(Value::as_i64)
            .map_or("n/a".into(), |c| c.to_string())
    );
    let state = |on: bool, good: &'static str, bad: &'static str| {
        widgets::pill(if on { good } else { bad }, if on { t.good } else { t.bad })
    };
    let time = figure(
        t,
        format!("{} ms", fmt::number(count("duration_ms") as f64)),
    );
    let mode = word("execution_mode");
    let mut out = col().w_full().gap(9.0);
    if let Some(trace) = trace {
        let mode = if mode.is_empty() {
            "local_worktree_isolated"
        } else {
            mode
        };
        let tampered = yes(d, "anti_tamper_reset");
        out = out
            .child(widgets::strong(t, "Agentic trajectory"))
            .child(facts(
                t,
                [
                    state(yes(output, "passed"), "passed", "failed"),
                    figure(t, fmt::count(count("turns_used"), "turn")),
                    figure(t, exit),
                    time,
                    parts::tag(t, logic::execution_mode(mode).to_string()),
                    widgets::pill(
                        if tampered {
                            "anti-tamper reset"
                        } else {
                            "tests untouched"
                        },
                        if tampered { t.warn } else { t.good },
                    ),
                ],
            ));
        let envs: Vec<String> = d
            .get("forwarded_envs")
            .and_then(Value::as_array)
            .map(|a| a.iter().map(logic::text_of).collect())
            .unwrap_or_default();
        if !envs.is_empty() {
            out = out.child(note(t, format!("Forwarded env: {}", envs.join(", "))));
        }
        if !trace.is_empty() {
            const COLUMNS: [Column; 4] = [
                number_col("Turn", 36.0),
                word_col("Action", 100.0),
                word_col("Status", 50.0),
                free_col("Summary", 1.0, 160.0),
            ];
            out = out.child(parts::table(
                t,
                "trace",
                &COLUMNS,
                trace.iter().enumerate().map(|(i, e)| {
                    let ok = yes(e, "ok");
                    let cell = |name: &str| e.get(name).map(logic::text_of).unwrap_or_default();
                    parts::line(
                        t,
                        i + 1 == trace.len(),
                        parts::cells(
                            &COLUMNS,
                            [
                                figure(t, cell("turn")),
                                parts::mono(t, cell("action")).truncate().shrink(),
                                widgets::pill(
                                    if ok { "ok" } else { "error" },
                                    if ok { t.good } else { t.bad },
                                ),
                                note(t, cell("summary")).shrink(),
                            ],
                        ),
                    )
                }),
            ));
        }
    } else {
        out = out
            .child(widgets::strong(t, "Patch execution proof"))
            .child(facts(
                t,
                [
                    state(
                        yes(d, "patch_applied"),
                        "patch applied",
                        "patch not applied",
                    ),
                    figure(t, exit),
                    time,
                    parts::tag(t, logic::execution_mode(mode).to_string()),
                ]
                .into_iter()
                .chain(yes(d, "timed_out").then(|| widgets::pill("timed out", t.bad))),
            ));
        if !word("apply_error").is_empty() {
            out = out.child(note(t, format!("Apply error: {}", word("apply_error"))));
        }
    }
    for (name, tail) in [
        ("stdout tail", word("stdout_tail")),
        ("stderr tail", word("stderr_tail")),
    ] {
        if !tail.is_empty() {
            out = out.child(note(t, name)).child(code(t, tail.to_string()));
        }
    }
    out
}

// ---- With and without a context file ----

fn points(delta: f64) -> String {
    let n = (delta * 100.0).round() as i64;
    if n > 0 {
        format!("+{n} pp")
    } else {
        format!("{n} pp")
    }
}

pub fn ab(app: &App, t: &Theme, id: i64) -> El {
    let path = state::ab_path(id);
    let answer = app.query::<AbDetail>(&path);
    let Some(d) = answer.data else {
        return match &answer.error {
            Some(error) => widgets::failed(t, error, path),
            None => widgets::card_loading(t, 260.0),
        };
    };
    let rate = |v: f64| format!("{:.0}%", v * 100.0);
    let shade = |v: f64| {
        if v > 1e-4 {
            t.good
        } else if v < -1e-4 {
            t.bad
        } else {
            t.text_2
        }
    };
    let i = &d.integrity;
    let quality = i
        .quality_comparison_valid
        .or(d.quality_comparison_valid)
        .unwrap_or(false);
    let cost = i
        .cost_comparison_valid
        .or(d.cost_comparison_valid)
        .unwrap_or(false);
    let checks = [
        ("Executed", i.executed),
        ("Comparable", i.comparable),
        ("Informative", i.informative),
        ("Replicated", i.replicated),
        ("Quality valid", quality),
        ("Cost valid", cost),
    ];
    let sum = |of: fn(&crate::data::AbModel) -> i64| {
        fmt::number(d.models.iter().map(of).sum::<i64>() as f64)
    };
    let mut out = col()
        .key("ab result")
        .w_full()
        .gap(13.0)
        .child(
            row()
                .w_full()
                .flex_wrap()
                .center_y()
                .gap(10.0)
                .child(widgets::pill(&*d.status, parts::state_color(t, &d.status)))
                .child(widgets::strong(
                    t,
                    format!("Baseline {}", rate(d.baseline_pass_rate)),
                ))
                .child(widgets::muted(t, "→"))
                .child(widgets::strong(
                    t,
                    format!("With Context {}", rate(d.optimized_pass_rate)),
                ))
                .child(
                    text(points(d.pass_rate_delta))
                        .font(digits(size::STRONG))
                        .color(shade(d.pass_rate_delta)),
                ),
        )
        .child(
            row()
                .w_full()
                .flex_wrap()
                .gap(6.0)
                .children(checks.map(|(name, on)| {
                    widgets::pill(
                        format!("{name}: {}", if on { "yes" } else { "no" }),
                        if on { t.good } else { t.warn },
                    )
                })),
        )
        .child(note(
            t,
            format!(
                "Truncations: {} baseline / {} optimized · Context token overhead: {} input tokens",
                sum(|m| m.baseline_truncation_count),
                sum(|m| m.optimized_truncation_count),
                sum(|m| m.context_overhead_input_tokens),
            ),
        ));
    if d.comparison_conclusive == Some(false) || !quality {
        let why = if d.inconclusive_reason.is_empty() {
            "Comparison is inconclusive."
        } else {
            &*d.inconclusive_reason
        };
        out = out.child(message(t.warn, t, format!("Inconclusive. {why}")));
    }
    if !d.evaluation_caveats.is_empty() {
        out = out.child(
            row()
                .w_full()
                .flex_wrap()
                .gap(6.0)
                .children(d.evaluation_caveats.iter().map(|c| parts::tag(t, &**c))),
        );
    }
    if !d.models.is_empty() {
        const COLUMNS: [Column; 9] = [
            free_col("Model", 1.0, 170.0),
            number_col("Baseline", 58.0),
            number_col("With Context", 80.0),
            number_col("Δ Pass", 58.0),
            number_col("Δ Latency", 66.0),
            number_col("Δ Cost", 78.0),
            number_col("Provider reliability", 112.0),
            number_col("Truncations", 72.0),
            number_col("Context tokens", 88.0),
        ];
        out = out.child(parts::table(
            t,
            "ab models",
            &COLUMNS,
            d.models.iter().enumerate().map(|(n, m)| {
                let sign = if m.cost_delta_usd > 0.0 {
                    "+"
                } else if m.cost_delta_usd < 0.0 {
                    "-"
                } else {
                    ""
                };
                parts::line(
                    t,
                    n + 1 == d.models.len(),
                    parts::cells(
                        &COLUMNS,
                        [
                            parts::mono(t, &*m.model).wrap().shrink(),
                            figure(t, rate(m.baseline_pass_rate)),
                            figure(t, rate(m.optimized_pass_rate)),
                            figure(t, points(m.pass_rate_delta)).color(shade(m.pass_rate_delta)),
                            figure(
                                t,
                                fmt::or_dash(m.latency_delta_ms, |ms| {
                                    format!("{}{ms:.0} ms", if ms > 0.0 { "+" } else { "" })
                                }),
                            ),
                            figure(
                                t,
                                if d.cost_comparison_valid == Some(false) {
                                    "inconclusive".into()
                                } else {
                                    format!("{sign}{}", fmt::usd(m.cost_delta_usd.abs()))
                                },
                            ),
                            figure(
                                t,
                                format!(
                                    "{} / {}",
                                    rate(m.baseline_provider_reliability),
                                    rate(m.optimized_provider_reliability)
                                ),
                            ),
                            figure(
                                t,
                                format!(
                                    "{} / {}",
                                    m.baseline_truncation_count, m.optimized_truncation_count
                                ),
                            ),
                            figure(t, fmt::number(m.context_overhead_input_tokens as f64)),
                        ],
                    ),
                )
            }),
        ));
    }
    if logic::is_running(&d.status) {
        out = out.child(
            el().key(format!("watch {path}"))
                .on_mount(move |app: &mut App, _| state::watch(app, path.clone())),
        );
    }
    out
}

// ---- Past runs ----

pub fn past_runs(app: &App, run: &RunState, t: &Theme) -> Screen {
    let answer = app.query::<Vec<RunRow>>("/api/arena/runs");
    let table = match (&answer.data, &answer.error) {
        (None, Some(error)) => widgets::failed(t, error, "/api/arena/runs"),
        (None, None) => widgets::card_loading(t, 200.0),
        (Some(runs), _) => {
            let runs: Vec<&RunRow> = runs
                .iter()
                .filter(|r| logic::is_finished(&r.status))
                .collect();
            if runs.is_empty() {
                widgets::empty(
                    t,
                    "No finished runs yet",
                    "Use Run a test to start one.",
                    None,
                )
            } else {
                runs_table(app, run, t, &runs)
            }
        }
    };
    Screen {
        body: col().w_full().gap(24.0).child(table).child(
            el().key("run-result")
                .w_full()
                .child(section(app, run, t, false)),
        ),
        layer: drawer(app, run, t),
    }
}

fn runs_table(app: &App, run: &RunState, t: &Theme, runs: &[&RunRow]) -> El {
    const COLUMNS: [Column; 6] = [
        word_col("Run", 62.0),
        word_col("Status", 170.0),
        free_col("Models", 1.0, 200.0),
        number_col("Progress", 66.0),
        number_col("Est. cost", 62.0),
        word_col("Created", 100.0),
    ];
    let shown = state::shown_run(app, run);
    let line = |i: usize, r: &RunRow| {
        let id = r.id;
        let line = parts::line(
            t,
            i + 1 == runs.len(),
            parts::cells(
                &COLUMNS,
                [
                    widgets::strong(t, format!("Run #{id}")),
                    widgets::pill(
                        logic::status_label(&r.status).to_string(),
                        parts::state_color(t, &r.status),
                    ),
                    parts::mono(
                        t,
                        r.models
                            .iter()
                            .map(|m| logic::short_model(m))
                            .collect::<Vec<_>>()
                            .join(", "),
                    )
                    .wrap()
                    .max_lines(2)
                    .shrink(),
                    figure(
                        t,
                        format!("{} / {}", r.completed_requests, r.total_requests),
                    ),
                    figure(t, fmt::usd(r.estimated_cost_usd)),
                    figure(t, fmt::short_date(&r.created_at)),
                ],
            ),
        )
        .key(id.to_string())
        .role("button")
        .label(format!("Run #{id}"))
        .focusable(true)
        .hover(t.text.alpha(0.05))
        .on_press(move |app: &mut App, _: &mut rune::Tx| {
            let run = &mut of(app).run;
            run.open = Some(id);
            run.cell = None;
        });
        if shown == Some(id) {
            line.fill(t.selected)
        } else {
            line
        }
    };
    parts::table(
        t,
        "past runs",
        &COLUMNS,
        runs.iter().enumerate().map(|(i, r)| {
            rune::memo(
                r.id.to_string(),
                (
                    shown == Some(r.id),
                    t.dark,
                    &r.status,
                    r.completed_requests,
                    i + 1 == runs.len(),
                ),
                || line(i, r),
            )
        }),
    )
}
