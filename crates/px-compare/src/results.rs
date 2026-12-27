//! "Results": the ranking of your models, and past runs.

use px_ui::api::params;
use px_ui::theme::{digits, size};
use px_ui::widgets::{self, Look};
use px_ui::{App, Screen, Theme, float, fmt};
use rune::{El, col, row, text};

use crate::data::*;
use crate::logic::{self, cost_per_pass, percent_1, plain_text, short_model, small_usd};
use crate::parts::{self, Column, figure, free_col, message, note, number_col, word_col};
use crate::result;
use crate::run::opens;
use crate::state::{self, Compare, List, of};

const OBJECTIVES: [(&str, &str); 4] = [
    ("best_quality", "Highest quality"),
    ("best_value", "Best value"),
    ("lowest_latency", "Lowest latency"),
    ("open_weight_best", "Open-weight only"),
];

pub fn view(app: &App, state: &Compare, t: &Theme, tabs: Option<El>) -> Screen {
    let kinds = widgets::segmented(
        t,
        "results view",
        &["Ranking", "Past runs"],
        usize::from(state.results.past_runs),
        |app, i, _| of(app).results.past_runs = i == 1,
    );
    let (body, layer) = if state.results.past_runs {
        let screen = result::past_runs(app, &state.run, t);
        (screen.body, screen.layer)
    } else {
        ranking(app, state, t)
    };
    Screen {
        body: widgets::page(
            t,
            "compare results",
            tabs.into_iter().chain([row().w_full().child(kinds), body]),
        ),
        layer,
    }
}

fn ranking(app: &App, state: &Compare, t: &Theme) -> (El, Vec<El>) {
    let r = &state.results;
    let mut layer = Vec::new();
    let benches = app
        .query::<Vec<Bench>>("/api/benchmarks")
        .data
        .unwrap_or_default();
    // Models are ranked on shared tasks, so open one task set: the one you
    // compared models on last.
    let runs = app.query::<Vec<RunRow>>("/api/arena/runs");
    let waiting = r.set.is_none() && runs.first_load();
    let set = r
        .set
        .unwrap_or_else(|| logic::run_to_show(runs.data.as_deref()?).map(|r| r.benchmark_id));
    let mut options = vec![(String::new(), "All task sets".to_string())];
    options.extend(
        benches
            .iter()
            .map(|b| (b.id.to_string(), logic::heading_text(&b.name))),
    );
    let list = float::select(
        t,
        "ranked set",
        "Task set",
        &options,
        &set.map_or(String::new(), |id| id.to_string()),
        state.list == Some(List::TaskSet),
        opens(List::TaskSet),
        |app, id, _| of(app).results.set = Some(id.parse().ok()),
        &mut layer,
    );
    let bar = row()
        .w_full()
        .flex_wrap()
        .center_y()
        .gap(12.0)
        .child(
            row()
                .center_y()
                .gap(9.0)
                .child(widgets::muted(t, "Task set"))
                .child(list),
        )
        .child(widgets::segmented(
            t,
            "objective",
            &OBJECTIVES.map(|o| o.1),
            r.objective,
            |app, i, _| of(app).results.objective = i,
        ))
        .child(widgets::segmented(
            t,
            "matched",
            &["Same tasks only", "All runs"],
            usize::from(r.exploratory),
            |app, i, _| of(app).results.exploratory = i == 1,
        ));
    let path = format!(
        "/api/leaderboard?{}",
        params(&[
            ("benchmark_id", set.map(|id| id.to_string())),
            ("objective", Some(OBJECTIVES[r.objective].0.into())),
            (
                "mode",
                Some(
                    if r.exploratory {
                        "exploratory"
                    } else {
                        "matched"
                    }
                    .into()
                )
            ),
        ])
    );
    let mut out = col().w_full().gap(18.0).child(bar);
    if waiting {
        return (
            out.child(widgets::card_loading(t, 150.0))
                .child(widgets::card_loading(t, 260.0)),
            layer,
        );
    }
    let answer = app.query::<Leaderboard>(&path);
    out = match (&answer.data, &answer.error) {
        (Some(board), _) => out.children(board_view(state, t, board)),
        (None, Some(error)) => out.child(widgets::failed(t, error, path)),
        _ => out
            .child(widgets::card_loading(t, 150.0))
            .child(widgets::card_loading(t, 260.0)),
    };
    (out.child(advisor(app, state, t)), layer)
}

fn board_view(state: &Compare, t: &Theme, board: &Leaderboard) -> Vec<El> {
    let r = &state.results;
    let mut out = Vec::new();
    if !board.suspect_tasks.is_empty() {
        out.push(col().key("suspects").w_full().role("alert").gap(8.0).padding(15.0).radius(12.0).fill(t.warn.alpha(0.09)).border(1.0, t.warn.alpha(0.3))
            .child(text("Suspect task(s) detected: 0% pass rate across multiple models — check prompt/answer key for harness bugs").font(size::STRONG).color(t.text).wrap())
            .children(board.suspect_tasks.iter().map(|s| {
                let title = if s.task_title.is_empty() { "Untitled task" } else { &s.task_title };
                let why = if s.warning.is_empty() { String::new() } else { format!(" · {}", s.warning) };
                parts::bullet(t, format!("#{} · {title} · {} attempted{why}", s.task_id, fmt::count(s.models_attempted, "model")))
            })));
    }
    if !board.models.is_empty() && !board.matched_caveat.is_empty() {
        out.push(message(t.warn, t, "These models did not run the same tasks with the same settings, so some results are left out of the ranking."));
        out.push(parts::disclosure(
            t,
            "caveat",
            "Show details",
            r.caveat_open,
            |app| {
                let r = &mut of(app).results;
                r.caveat_open = !r.caveat_open;
            },
            || note(t, &*board.matched_caveat),
        ));
    }
    if board.models.is_empty() {
        out.push(widgets::empty(
            t,
            "No results for this choice yet",
            "Run a test with two or more models, or choose All runs.",
            None,
        ));
    } else {
        let named = || {
            board
                .recommendations
                .get(OBJECTIVES[r.objective].0)
                .cloned()
                .flatten()
        };
        if let Some(pick) = board.selected_recommendation.clone().or_else(named) {
            out.push(best_pick(t, board, &pick, OBJECTIVES[r.objective].1));
        }
        out.push(models_table(t, board));
    }
    if let Some(e) = board
        .escalation_simulation
        .as_ref()
        .filter(|e| e.estimated_cost_reduction_pct > 0.0)
    {
        out.push(cheap_first(t, e));
    }
    out.push(parts::disclosure(
        t,
        "method",
        "How this ranking is calculated",
        r.method_open,
        |app| {
            let r = &mut of(app).results;
            r.method_open = !r.method_open;
        },
        || {
            let weights = if board.workload_weights.is_empty() {
                "No workload categories observed yet.".into()
            } else {
                board
                    .workload_weights
                    .iter()
                    .map(|w| format!("{} {:.0}%", w.category, w.weight * 100.0))
                    .collect::<Vec<_>>()
                    .join(" · ")
            };
            col()
                .w_full()
                .gap(7.0)
                .child(note(
                    t,
                    format!(
                        "Workload weights: {weights} · {}",
                        fmt::count(board.workload_total_tasks, "observed task")
                    ),
                ))
                .children(board.notes.iter().map(|n| parts::bullet(t, &**n)))
        },
    ));
    out
}

fn best_pick(t: &Theme, board: &Leaderboard, pick: &Pick, objective: &str) -> El {
    // Ranking counts only complete answers, so a model that is cut off often
    // can still lead. Say how many answers are missing.
    let missing = board
        .models
        .iter()
        .find(|m| m.model == pick.model && m.errors > 0)
        .map(|m| {
            format!(
                "{} of its {} were missing or cut off. They do not count in the pass rate here.",
                m.errors,
                fmt::count(m.errors + m.attempts, "answer")
            )
        });
    let cost = pick
        .cost_per_pass
        .map_or("Cost per pass unavailable".into(), |c| {
            format!("Cost per pass {}", cost_per_pass(Some(c)))
        });
    let time = pick
        .median_latency_ms
        .map_or("Latency unavailable".into(), |ms| {
            format!("Typical time {:.1} s", ms / 1000.0)
        });
    widgets::card(t)
        .key("best pick")
        .gap(7.0)
        .child(
            row()
                .center_y()
                .gap(9.0)
                .child(widgets::muted(t, "Best pick"))
                .child(parts::tag(t, objective.to_string())),
        )
        .child(
            text(short_model(&pick.model))
                .font(size::TITLE.lh(26.0))
                .color(t.text)
                .wrap(),
        )
        .child(note(t, plain_text(&pick.reason)))
        .children(missing.map(|m| text(m).font(size::SMALL).color(t.warn).wrap()))
        .child(parts::facts(
            t,
            [
                figure(t, format!("Pass rate {}", percent_1(Some(pick.pass_rate)))),
                figure(t, cost),
                figure(t, time),
            ],
        ))
}

fn models_table(t: &Theme, board: &Leaderboard) -> El {
    const PLAIN: [Column; 7] = [
        number_col("#", 22.0),
        free_col("Model", 1.0, 215.0),
        number_col("Pass rate", 66.0),
        number_col("Errors", 56.0),
        number_col("Typical time", 78.0),
        number_col("Cost per pass", 88.0),
        number_col("Tasks", 44.0),
    ];
    const WEIGHTED: [Column; 8] = [
        PLAIN[0],
        PLAIN[1],
        PLAIN[2],
        PLAIN[3],
        number_col("Weighted pass rate", 112.0),
        PLAIN[4],
        PLAIN[5],
        PLAIN[6],
    ];
    let weighted = board.models.iter().any(|m| m.weighted_pass_rate.is_some());
    let columns: &[Column] = if weighted { &WEIGHTED } else { &PLAIN };
    let models = logic::ranked(&board.models);
    let last = models.len().saturating_sub(1);
    parts::table(
        t,
        "ranking",
        columns,
        models.into_iter().enumerate().map(|(i, m)| {
            let coverage = m.weighted_coverage.map(|c| {
                let missing = if m.missing_categories.is_empty() {
                    String::new()
                } else {
                    format!(" · missing: {}", m.missing_categories.join(", "))
                };
                text(format!("workload coverage {:.0}%{missing}", c * 100.0))
                    .font(size::CAPTION)
                    .color(t.muted)
                    .wrap()
            });
            let name = col()
                .w_full()
                .gap(3.0)
                .child(
                    row()
                        .w_full()
                        .flex_wrap()
                        .center_y()
                        .gap(7.0)
                        .child(
                            parts::mono(t, logic::display_model(&m.model).to_string())
                                .color(t.text)
                                .wrap()
                                .shrink()
                                .help(m.model.clone()),
                        )
                        .children(m.open_weight.then(|| parts::tag(t, "open-weight"))),
                )
                .children(coverage);
            let mut cells = vec![
                figure(t, (i + 1).to_string()),
                name,
                figure(t, percent_1(Some(m.pass_rate))).color(t.text),
                figure(t, percent_1(Some(m.provider_error_rate))),
            ];
            if weighted {
                cells.push(figure(t, percent_1(m.weighted_pass_rate)));
            }
            cells.extend([
                figure(
                    t,
                    fmt::or_dash(m.median_latency_ms, |ms| format!("{:.1} s", ms / 1000.0)),
                ),
                figure(t, cost_per_pass(m.cost_per_pass)),
                figure(t, fmt::number(m.tasks_evaluated as f64)),
            ]);
            parts::line(t, i == last, parts::cells(columns, cells)).key(m.model.clone())
        }),
    )
}

fn cheap_first(t: &Theme, e: &Escalation) -> El {
    let part = |name: &str, models: String, rate: f64, cost: f64| {
        col()
            .grow(1.0)
            .flex_basis(230.0)
            .gap(5.0)
            .child(note(t, name.to_string()))
            .child(parts::mono(t, models).color(t.text).wrap())
            .child(note(
                t,
                format!(
                    "Pass rate {} · cost {}",
                    percent_1(Some(rate)),
                    small_usd(cost)
                ),
            ))
    };
    widgets::card(t)
        .key("cheap first")
        .child(
            row()
                .flex_wrap()
                .center_y()
                .gap(9.0)
                .child(widgets::heading(
                    t,
                    "What if you try the cheap model first?",
                ))
                .child(parts::tag(
                    t,
                    fmt::count(e.matched_tasks.len() as i64, "matched task"),
                )),
        )
        .child(
            row()
                .w_full()
                .flex_wrap()
                .items_start()
                .gap(18.0)
                .child(part(
                    "Always the strongest model",
                    short_model(&e.always_frontier_model),
                    e.always_frontier_pass_rate,
                    e.always_frontier_cost_usd,
                ))
                .child(part(
                    "Cheap model, then the strong one if it fails",
                    format!(
                        "{} → {}",
                        short_model(&e.daily_driver_model),
                        short_model(&e.escalation_model)
                    ),
                    e.simulated_pass_rate,
                    e.simulated_cost_usd,
                ))
                .child(
                    col()
                        .grow(1.0)
                        .flex_basis(170.0)
                        .gap(5.0)
                        .child(note(t, "Estimated saving"))
                        .child(
                            text(format!("{:.1}%", e.estimated_cost_reduction_pct))
                                .font(digits(size::FIGURE))
                                .color(t.text),
                        )
                        .child(note(t, "Calculated from past runs")),
                ),
        )
}

const TASKS: [&str; 4] = ["10", "25", "50", "100"];
const USES: [&str; 3] = ["authoring", "triage", "daily_driver"];

/// Published numbers of other people. They load only when someone looks.
fn advisor(app: &App, state: &Compare, t: &Theme) -> El {
    parts::disclosure(
        t,
        "advisor",
        "Published scores and prices (other people's tests, not yours)",
        state.results.advisor_open,
        |app| {
            let r = &mut of(app).results;
            r.advisor_open = !r.advisor_open;
        },
        || advisor_open(app, state, t),
    )
}

fn advisor_open(app: &App, state: &Compare, t: &Theme) -> El {
    let a = &state.results.advisor;
    let path = format!(
        "/api/benchmarks/model-advisor?tasks={}&eval_mode={}&objective={}",
        TASKS[a.tasks],
        if a.agentic { "agentic" } else { "patch" },
        USES[a.objective]
    );
    let answer = app.query::<Advisor>(&path);
    let out =
        widgets::card(t)
            .child(
                row()
                    .w_full()
                    .flex_wrap()
                    .center_y()
                    .gap(10.0)
                    .child(widgets::heading(t, "Cost & AA Model Advisor"))
                    .children(answer.data.as_ref().map(|d| {
                        note(t, format!("Catalog {} · model catalog", d.catalog_version))
                    })),
            )
            .child(
                row()
                    .w_full()
                    .flex_wrap()
                    .center_y()
                    .gap(10.0)
                    .child(widgets::segmented(
                        t,
                        "advisor tasks",
                        &["10 tasks", "25", "50", "100"],
                        a.tasks,
                        |app, i, _| of(app).results.advisor.tasks = i,
                    ))
                    .child(widgets::segmented(
                        t,
                        "advisor mode",
                        &["Patch", "Agentic"],
                        usize::from(a.agentic),
                        |app, i, _| of(app).results.advisor.agentic = i == 1,
                    ))
                    .child(widgets::segmented(
                        t,
                        "advisor use",
                        &["Writing code", "Triage", "Daily use"],
                        a.objective,
                        |app, i, _| of(app).results.advisor.objective = i,
                    ))
                    .child(parts::button_if(
                        t,
                        !a.busy,
                        "sync",
                        if a.busy { "Syncing…" } else { "Sync AA API" },
                        Look::Plain,
                        |app, _| state::sync_advisor(app),
                    )),
            )
            .children(parts::notice(t, &a.notice));
    let Some(d) = answer.data else {
        return out.child(match &answer.error {
            Some(error) => widgets::failed(t, error, path),
            None => widgets::skeleton(t, 420.0, 180.0),
        });
    };
    let c = &d.cost_estimate;
    let k = |n: i64| fmt::compact(n as f64);
    let stat = |name: String, value: String, lines: Vec<String>| {
        col()
            .grow(1.0)
            .flex_basis(230.0)
            .gap(4.0)
            .child(note(t, name))
            .child(text(value).font(digits(size::HEADING)).color(t.text))
            .children(
                lines
                    .into_iter()
                    .map(|l| text(l).font(size::CAPTION).color(t.muted).wrap()),
            )
    };
    let or_na = |s: &str| {
        if s.is_empty() {
            "n/a".to_string()
        } else {
            s.to_string()
        }
    };
    let savings = if c.funnel_savings_ratio_vs_naive != 0.0 {
        format!("{:.1}× vs naive", c.funnel_savings_ratio_vs_naive)
    } else {
        "savings n/a".into()
    };
    let stats = row()
        .w_full()
        .flex_wrap()
        .items_start()
        .gap(18.0)
        .child(stat(
            "Deterministic funnel (stages 0–2)".into(),
            "0 tokens · $0.00".into(),
            vec![
                format!(
                    "Naive full-transcript reading: {} tokens · {} · {}",
                    k(c.naive_bruteforce_tokens),
                    fmt::count(d.corpus.sessions, "session"),
                    fmt::count(d.corpus.events, "event")
                ),
                format!(
                    "Recommended funnel total: {} tokens · {} · {savings}",
                    k(c.total_recommended_tokens),
                    fmt::usd(c.total_recommended_cost_usd)
                ),
            ],
        ))
        .child(stat(
            "Grounded authoring + audit".into(),
            fmt::usd(c.grounded_authoring_audit.estimated_cost_usd),
            vec![format!(
                "{} in / {} out · {}",
                k(c.grounded_authoring_audit.input_tokens),
                k(c.grounded_authoring_audit.output_tokens),
                or_na(&c.grounded_authoring_audit.model)
            )],
        ))
        .child(stat(
            format!("Per-model evaluation ({})", d.eval_mode),
            fmt::usd(c.per_model_eval.estimated_cost_usd),
            vec![format!(
                "{} in / {} out for {}",
                k(c.per_model_eval.input_tokens),
                k(c.per_model_eval.output_tokens),
                fmt::count(d.tasks, "task")
            )],
        ))
        .child(stat(
            "Verified / candidate environments".into(),
            format!(
                "{} / {}",
                d.corpus.verified_environments, d.corpus.candidate_environments
            ),
            vec![format!(
                "AA authoring top: {}",
                or_na(
                    d.authoring_recommendations
                        .first()
                        .map_or("", |r| &r.display_name)
                )
            )],
        ));
    let rows: Vec<(&str, &Advised)> = match a.objective {
        0 => d
            .authoring_recommendations
            .iter()
            .take(6)
            .map(|r| (&*r.provider_family, r))
            .collect(),
        1 => d
            .triage_recommendations
            .iter()
            .take(6)
            .map(|r| (&*r.provider_family, r))
            .collect(),
        _ => [
            ("Best quality", &d.daily_driver.best_quality),
            ("Best value", &d.daily_driver.best_value),
            ("Lowest cost", &d.daily_driver.lowest_cost),
        ]
        .into_iter()
        .filter_map(|(name, r)| Some((name, r.as_ref()?)))
        .collect(),
    };
    const FAMILY: [Column; 7] = [
        free_col("Model", 1.0, 210.0),
        word_col("Family", 90.0),
        number_col("AA coding", 64.0),
        number_col("AA intelligence", 92.0),
        number_col("Blended $/M", 78.0),
        number_col("Est. corpus eval cost", 126.0),
        word_col("Fireworks", 66.0),
    ];
    const ROLE: [Column; 7] = [
        FAMILY[0],
        word_col("Role", 90.0),
        FAMILY[2],
        FAMILY[3],
        FAMILY[4],
        FAMILY[5],
        FAMILY[6],
    ];
    let columns = if a.objective == 2 { &ROLE } else { &FAMILY };
    let table = if rows.is_empty() {
        note(t, "No recommendations match this objective and budget.")
    } else {
        parts::table(
            t,
            "advised",
            columns,
            rows.iter().enumerate().map(|(i, (role, r))| {
                parts::line(
                    t,
                    i + 1 == rows.len(),
                    parts::cells(
                        columns,
                        [
                            col()
                                .gap(2.0)
                                .child(parts::mono(t, &*r.model_id).color(t.text))
                                .child(text(&*r.display_name).font(size::CAPTION).color(t.muted)),
                            note(t, role.to_string()),
                            figure(t, format!("{:.1}", r.aa_coding_index)),
                            figure(t, format!("{:.1}", r.aa_intelligence_index)),
                            figure(t, format!("${:.2}", r.blended_cost_usd_per_m)),
                            figure(t, fmt::usd(r.estimated_corpus_cost_usd)),
                            note(
                                t,
                                if r.fireworks_available {
                                    "available"
                                } else {
                                    "reference"
                                },
                            ),
                        ],
                    ),
                )
                .key(format!("{role} {}", r.model_id))
            }),
        )
    };
    let mut tips = Vec::new();
    if let Some(r) = d.triage_recommendations.first() {
        tips.push(format!(
            "Triage: {} (${:.2}/M)",
            r.model_id, r.blended_cost_usd_per_m
        ));
    }
    if d.cross_family_audit_pair.len() >= 2 {
        tips.push(format!(
            "Audit pair: {}",
            d.cross_family_audit_pair
                .iter()
                .map(|r| &*r.model_id)
                .collect::<Vec<_>>()
                .join(" + ")
        ));
    }
    if let Some(r) = &d.daily_driver.best_value {
        tips.push(format!("Daily value: {}", r.model_id));
    }
    out.child(stats).child(table).child(
        row()
            .w_full()
            .flex_wrap()
            .gap(6.0)
            .children(tips.into_iter().map(|tip| parts::tag(t, tip))),
    )
}
