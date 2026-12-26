//! "Commit replay": past fixes of yours, checked and made into tasks.

use px_ui::route::CompareTab;
use px_ui::theme::size;
use px_ui::widgets::{self, Look};
use px_ui::{App, Route, Screen, Theme, float, fmt};
use rune::{El, col, el, row, text};

use crate::data::*;
use crate::logic::{self, heading_text};
use crate::parts::{self, Column, code, facts, figure, free_col, message, note, word_col};
use crate::run::opens;
use crate::state::{self, Compare, List, ReplayState, Work, of};

const STATES: [(&str, &str); 6] = [
    ("", "All statuses"),
    ("candidate", "Candidate"),
    ("draft", "Draft"),
    ("ready", "Ready"),
    ("verified", "Verified"),
    ("failed", "Failed"),
];

const STEPS: [(&str, &str); 3] = [
    (
        "1. Find",
        "Palinex looks in your history for sessions that ended in a commit.",
    ),
    (
        "2. Check",
        "It rebuilds the old code and makes sure your tests fail before the fix and pass after it.",
    ),
    (
        "3. Compare",
        "A checked commit becomes a task. Run models on it and see who fixes your real bug.",
    ),
];

pub fn view(app: &App, state: &Compare, t: &Theme, tabs: Option<El>) -> Screen {
    let r = &state.replay;
    let mut layer = Vec::new();
    let steps = row()
        .key("steps")
        .w_full()
        .flex_wrap()
        .items_start()
        .gap(20.0)
        .children(STEPS.map(|(name, about)| {
            col()
                .grow(1.0)
                .flex_basis(220.0)
                .gap(3.0)
                .child(widgets::strong(t, name))
                .child(note(t, about))
        }));
    let options = STATES.map(|(id, label)| (id.to_string(), label.to_string()));
    let list = float::select(
        t,
        "env status",
        "Environment status filter",
        &options,
        STATES[r.status].0,
        state.list == Some(List::EnvStatus),
        opens(List::EnvStatus),
        |app, id, _| of(app).replay.status = STATES.iter().position(|s| s.0 == id).unwrap_or(0),
        &mut layer,
    );
    let project = r.project.map(|id| {
        widgets::button(
            t,
            "clear project",
            &format!("Project #{id}  ✕"),
            Look::Plain,
            |app, _| of(app).replay.project = None,
        )
        .label("Clear project filter")
    });
    let busy = r.busy == Some(Work::Discover);
    let bar = row()
        .key("bar")
        .w_full()
        .flex_wrap()
        .center_y()
        .gap(12.0)
        .child(widgets::muted(t, "Status"))
        .child(list)
        .children(project)
        .child(el().grow(1.0))
        .child(parts::button_if(
            t,
            r.busy.is_none(),
            "find commits",
            if busy { "Searching…" } else { "Find commits" },
            Look::Main,
            |app, _| state::discover(app),
        ));
    let path = if r.status == 0 {
        "/api/environments".to_string()
    } else {
        format!("/api/environments?status={}", STATES[r.status].0)
    };
    let answer = app.query::<EnvList>(&path);
    let mut parts_of_page = vec![steps, bar];
    parts_of_page.extend(parts::notice(t, &r.notice));
    match (&answer.data, &answer.error) {
        (Some(list), _) => parts_of_page.extend(inventory(t, r, list)),
        (None, Some(error)) => parts_of_page.push(widgets::failed(t, error, path)),
        _ => parts_of_page.extend([
            widgets::card_loading(t, 84.0).key("loading 1"),
            widgets::card_loading(t, 200.0).key("loading 2"),
        ]),
    }
    parts_of_page.push(parts::disclosure(
        t,
        "where",
        "Where the tests run",
        r.where_open,
        |app| {
            let r = &mut of(app).replay;
            r.where_open = !r.where_open;
        },
        || {
            let answer = app.query::<Backends>("/api/environments/backends");
            let Some(b) = answer.data else {
                return match &answer.error {
                    Some(error) => widgets::failed(t, error, "/api/environments/backends"),
                    None => note(t, "Loading…"),
                };
            };
            let can = |on: bool| if on { "available" } else { "unavailable" };
            row()
                .w_full()
                .flex_wrap()
                .center_y()
                .gap(8.0)
                .child(parts::tag(
                    t,
                    format!("This computer: {}", can(b.local_worktree)),
                ))
                .child(parts::tag(t, format!("Docker: {}", can(b.local_docker))))
                .child(parts::tag(t, "Remote server: Experimental"))
                .child(note(
                    t,
                    format!("Default: {}", logic::execution_mode(&b.default_backend)),
                ))
        },
    ));
    if let Some(id) = r.open {
        layer.extend(drawer(app, state, t, id));
    }
    Screen {
        body: widgets::page(t, "compare replay", tabs.into_iter().chain(parts_of_page)),
        layer,
    }
}

fn title_of(env: &Env) -> String {
    let said = |name: &str| {
        env.spec_json
            .0
            .get(name)
            .map(logic::text_of)
            .filter(|s| !s.is_empty())
    };
    let text = heading_text(
        &said("session_title")
            .or_else(|| said("objective"))
            .unwrap_or_default(),
    );
    let usable = !text.is_empty()
        && !text.starts_with(['<', '{', '['])
        && !text.starts_with("Base directory for this skill");
    if usable {
        text
    } else {
        heading_text(&env.name)
    }
}

fn inventory(t: &Theme, r: &ReplayState, list: &EnvList) -> Vec<El> {
    let s = &list.summary;
    let counts = [
        ("Found", s.discovered_candidates),
        ("Code on this computer", s.workspace_available),
        ("Has a test command", s.acceptance_evidence),
        ("Ready to check", s.reconstruction_ready),
        ("Checked", s.independently_verified),
    ];
    let strip = row()
        .w_full()
        .flex_wrap()
        .gap(10.0)
        .children(counts.map(|(name, n)| {
            widgets::stat(t, name, fmt::number(n as f64), None).flex_basis(150.0)
        }));
    let envs: Vec<&Env> = list
        .environments
        .iter()
        .filter(|e| r.project.is_none() || e.project_id == r.project)
        .collect();
    if envs.is_empty() {
        return vec![
            strip,
            widgets::empty(
                t,
                "No commits here yet",
                "Choose Find commits to search your history.",
                None,
            ),
        ];
    }
    const COLUMNS: [Column; 5] = [
        free_col("Commit task", 1.0, 220.0),
        word_col("Project", 120.0),
        word_col("Language", 74.0),
        word_col("Status", 104.0),
        word_col("Test command", 170.0),
    ];
    let shown = if r.all {
        envs.len()
    } else {
        envs.len().min(10)
    };
    let rows = envs[..shown].iter().enumerate().map(|(i, e)| {
        rune::memo(
            e.id.to_string(),
            (&e.status, &e.verify_cmd, i + 1 == shown, t.dark),
            || {
                let id = e.id;
                let or_dash = |s: &str| {
                    if s.is_empty() {
                        "—".to_string()
                    } else {
                        s.to_string()
                    }
                };
                let title = title_of(e);
                parts::line(
                    t,
                    i + 1 == shown,
                    parts::cells(
                        &COLUMNS,
                        [
                            widgets::strong(t, title.clone())
                                .truncate()
                                .shrink()
                                .help(e.name.clone()),
                            note(t, or_dash(&e.project_name)).max_lines(1).shrink(),
                            note(t, or_dash(&e.language)),
                            text(logic::env_status(&e.status).to_string())
                                .font(size::SMALL)
                                .color(parts::state_color(t, &e.status)),
                            parts::mono(t, logic::short_command(&e.verify_cmd))
                                .truncate()
                                .shrink()
                                .help(e.verify_cmd.clone()),
                        ],
                    ),
                )
                .role("button")
                .label(title)
                .focusable(true)
                .hover(t.text.alpha(0.05))
                .on_press(move |app: &mut App, _: &mut rune::Tx| state::open_env(app, id))
            },
        )
    });
    let mut out = vec![strip, parts::table(t, "envs", &COLUMNS, rows)];
    if envs.len() > 10 {
        let label = if r.all {
            "Show fewer".into()
        } else {
            format!("Show all {}", envs.len())
        };
        out.push(parts::link(t, "all envs", label, |app, _| {
            let r = &mut of(app).replay;
            r.all = !r.all;
        }));
    }
    out
}

fn group(t: &Theme, name: &str, body: Vec<El>) -> El {
    col()
        .key(name.to_string())
        .w_full()
        .gap(10.0)
        .child(widgets::heading(t, name))
        .children(body)
}

fn drawer(app: &App, state: &Compare, t: &Theme, id: i64) -> Vec<El> {
    let p = &state.replay.panel;
    let path = state::env_path(id);
    let answer = app.query::<Env>(&path);
    let close = |app: &mut App, _: &mut rune::Tx| of(app).replay.open = None;
    let mut layer = Vec::new();
    let Some(e) = answer.data else {
        let body = match &answer.error {
            Some(error) => widgets::failed(t, error, path),
            None => widgets::skeleton(t, 420.0, 200.0),
        };
        return float::drawer(
            t,
            "environment",
            "Environment",
            &format!("Environment #{id}"),
            None,
            vec![body],
            close,
        );
    };
    let busy = state.replay.busy;
    let act = |work: Work, now: &str, idle: &str, look: Look, ready: bool, go: fn(&mut App)| {
        parts::button_if(
            t,
            ready && busy.is_none(),
            idle,
            if busy == Some(work) { now } else { idle },
            look,
            move |app, _| go(app),
        )
    };
    let language = if e.language.is_empty() {
        "language unknown"
    } else {
        &*e.language
    };
    let repo = if e.repo_path.is_empty() {
        "not available"
    } else {
        &*e.repo_path
    };
    let session = if e.source_session_id.is_empty() {
        String::new()
    } else {
        format!(" · session {}", e.source_session_id)
    };
    let mut body = vec![
        facts(
            t,
            [
                parts::tag(t, &*e.origin_label),
                widgets::pill(&*e.status, parts::state_color(t, &e.status)),
                widgets::muted(t, language.to_string()),
            ],
        ),
        note(t, &*e.origin_description),
        note(t, format!("Repo: {repo}{session}")),
    ];
    if !e.dependency_chips.is_empty() {
        body.push(
            row()
                .w_full()
                .flex_wrap()
                .gap(6.0)
                .children(e.dependency_chips.iter().map(|c| parts::tag(t, &**c))),
        );
    }
    if !e.verify_cmd_warning.is_empty() {
        body.push(message(t.warn, t, &*e.verify_cmd_warning));
    }
    body.extend(parts::notice(t, &p.notice));

    let modes = [
        (
            "blind_repo_tree".to_string(),
            "Blind repo tree (no file hint)".to_string(),
        ),
        (
            "guided".to_string(),
            "Guided (with distractor files)".to_string(),
        ),
    ];
    let mode = float::select(
        t,
        "context mode",
        "Benchmark context mode",
        &modes,
        &modes[usize::from(p.guided)].0,
        state.list == Some(List::EnvContext),
        opens(List::EnvContext),
        |app, id, _| of(app).replay.panel.guided = id == "guided",
        &mut layer,
    );
    let mut steps = vec![
        row().child(act(
            Work::Mine,
            "Mining…",
            "Mine Git Diff",
            Look::Plain,
            true,
            state::mine,
        )),
        parts::field(t, "Context mode", mode, ""),
        row().child(act(
            Work::Compile,
            "Compiling…",
            "Compile Executable Benchmark",
            Look::Plain,
            true,
            state::compile,
        )),
    ];
    let short = |sha: &str| sha.chars().take(10).collect::<String>();
    if let Some(m) = &p.mined {
        steps.push(note(
            t,
            format!(
                "{} → {} · {} · test_patch {} chars · code_patch {} chars",
                short(&m.base_commit),
                short(&m.end_commit),
                fmt::count(m.target_files.len() as i64, "target file"),
                m.test_patch.chars().count(),
                m.code_patch.chars().count()
            ),
        ));
    }
    if !e.verify_cmd.is_empty() {
        steps.push(parts::check(t, "confirm run", "Confirm isolated temporary worktree execution of the verify command (no real working tree changes)", p.confirmed,
            |app| { let p = &mut of(app).replay.panel; p.confirmed = !p.confirmed; }));
        steps.push(row().child(act(
            Work::Verify,
            "Running gate…",
            "Run Fail→Pass Gate",
            Look::Main,
            p.confirmed,
            state::verify,
        )));
    }
    let history = app
        .query::<Vec<Proof>>(&format!("{path}/verifications"))
        .data
        .unwrap_or_default();
    if let Some(proof) = p.proof.as_deref().or(history.first()) {
        steps.push(proof_view(t, proof, p.patches));
    }
    if let Some((set, tasks, status)) = &p.compiled {
        let set = *set;
        steps.push(note(
            t,
            format!(
                "Compiled benchmark #{set} ({}, {status})",
                fmt::count(*tasks, "task")
            ),
        ));
        steps.push(parts::link(
            t,
            "open compiled",
            "Open compiled benchmark",
            move |app, _| {
                of(app).replay.open = None;
                state::open_set(app, set);
                app.go(Route::Compare(CompareTab::Sets));
            },
        ));
    }
    if !history.is_empty() {
        steps.push(note(
            t,
            format!(
                "{} stored.",
                fmt::count(history.len() as i64, "verification record")
            ),
        ));
    }
    body.push(group(t, "Executable proof pipeline", steps));

    body.push(group(
        t,
        "Evidence checklist",
        e.checklist
            .iter()
            .map(|c| {
                let word = match &*c.status {
                    "available" => "Available",
                    "partial" => "Partial",
                    _ => "Missing",
                };
                row()
                    .key(c.key.clone())
                    .w_full()
                    .items_start()
                    .gap(12.0)
                    .child(el().w(74.0).child(widgets::pill(
                        word,
                        parts::state_color(
                            t,
                            if word == "Missing" {
                                "missing"
                            } else {
                                &c.status
                            },
                        ),
                    )))
                    .child(
                        col()
                            .grow(1.0)
                            .w(0.0)
                            .gap(3.0)
                            .child(widgets::strong(t, &*c.label).wrap())
                            .child(note(t, &*c.detail))
                            .children((!c.evidence.is_empty()).then(|| {
                                text(c.evidence.join(" · "))
                                    .font(size::CAPTION.mono())
                                    .color(t.muted)
                                    .wrap()
                            })),
                    )
            })
            .collect(),
    ));
    if !e.candidate_commits.is_empty() {
        body.push(group(
            t,
            "Candidate commits",
            e.candidate_commits
                .iter()
                .map(|c| {
                    let sha = c.sha.clone();
                    row()
                        .key(c.sha.clone())
                        .role("button")
                        .label(c.label.clone())
                        .focusable(true)
                        .w_full()
                        .center_y()
                        .gap(10.0)
                        .px(10.0)
                        .py(7.0)
                        .radius(8.0)
                        .hover(t.text.alpha(0.06))
                        .help(c.label.clone())
                        .on_press(move |app: &mut App, _: &mut rune::Tx| {
                            of(app).replay.panel.base = rune::TextEdit::new(&sha)
                        })
                        .child(parts::mono(t, short(&c.sha)))
                        .child(
                            note(
                                t,
                                if c.subject.is_empty() {
                                    &*c.label
                                } else {
                                    &*c.subject
                                },
                            )
                            .max_lines(1)
                            .grow(1.0)
                            .w(0.0),
                        )
                        .child(widgets::muted(t, &*c.committed_at))
                })
                .collect(),
        ));
    }
    body.push(group(
        t,
        "Editable fields",
        vec![
            parts::field(
                t,
                "Base commit",
                parts::input(t, "Base commit", "Commit SHA", &p.base, |c| {
                    &mut c.replay.panel.base
                })
                .build(&t.kit),
                "",
            )
            .w_full(),
            parts::field(
                t,
                "Verify command",
                parts::input(t, "Verify command", "e.g. cargo test", &p.verify, |c| {
                    &mut c.replay.panel.verify
                })
                .build(&t.kit),
                "",
            )
            .w_full(),
            // Saving before the fields are filled would erase what is stored.
            row()
                .flex_wrap()
                .gap(8.0)
                .child(act(
                    Work::Save,
                    "Saving…",
                    "Save fields",
                    Look::Plain,
                    p.filled,
                    state::save_env,
                ))
                .child(act(
                    Work::Preflight,
                    "Checking…",
                    "Pre-flight check",
                    Look::Plain,
                    p.filled,
                    state::preflight,
                )),
        ],
    ));
    if let Some(c) = &p.checked {
        body.push(group(t, "Pre-flight result", preflight_view(t, c)));
    }
    let mut hand = vec![
        row()
            .flex_wrap()
            .gap(8.0)
            .child(act(
                Work::Export,
                "Preparing…",
                "Export manifest",
                Look::Plain,
                true,
                state::export_env,
            ))
            .child(widgets::button(
                t,
                "send",
                "Send to Benchmarks",
                Look::Plain,
                move |app, _| state::send_to_sets(app, id),
            )),
    ];
    if let Some(manifest) = &p.manifest {
        let copy = manifest.clone();
        hand.push(note(
            t,
            "Redacted manifest: no raw paths, secrets, project names, or source session ids.",
        ));
        hand.push(code(t, manifest.clone()));
        hand.push(row().child(widgets::button(
            t,
            "copy manifest",
            "Copy",
            Look::Quiet,
            move |app, tx| {
                tx.copy(copy.to_string());
                app.toast("Copied the manifest.", false, tx);
            },
        )));
    }
    body.push(group(t, "Export & handoff", hand));
    let mut out = float::drawer(
        t,
        "environment",
        "Environment",
        &heading_text(&e.name),
        None,
        body,
        close,
    );
    out.extend(layer);
    out
}

fn proof_view(t: &Theme, p: &Proof, patches: bool) -> El {
    let exit = |code: Option<i64>| code.map_or("n/a".into(), |c| c.to_string());
    let mut out = col()
        .key("proof")
        .w_full()
        .gap(8.0)
        .padding(13.0)
        .radius(11.0)
        .fill(t.text.alpha(0.05))
        .child(facts(
            t,
            [
                widgets::pill(
                    if p.verified_fail_to_pass {
                        "verified fail→pass"
                    } else {
                        "not verified"
                    },
                    if p.verified_fail_to_pass {
                        t.good
                    } else {
                        t.bad
                    },
                ),
                figure(
                    t,
                    format!(
                        "Fail-Before exit {} → Pass-After exit {}",
                        exit(p.fail_before_exit),
                        exit(p.pass_after_exit)
                    ),
                ),
                parts::tag(t, logic::execution_mode(&p.execution_mode).to_string()),
                figure(t, format!("{} ms", fmt::number(p.duration_ms as f64))),
            ],
        ));
    if !p.forwarded_envs.is_empty() {
        out = out.child(note(
            t,
            format!("Forwarded env: {}", p.forwarded_envs.join(", ")),
        ));
    }
    if !p.preview_url.is_empty() {
        out = out.child(note(t, format!("Preview: {}", p.preview_url)));
    }
    if !p.error_message.is_empty() {
        out = out.child(note(t, format!("Gate note: {}", p.error_message)));
    }
    let or_none = |s: &str| {
        if s.is_empty() {
            "(none)".to_string()
        } else {
            s.to_string()
        }
    };
    out.child(parts::disclosure(
        t,
        "patches",
        "test_patch / code_patch diff preview",
        patches,
        |app| {
            let p = &mut of(app).replay.panel;
            p.patches = !p.patches;
        },
        || {
            col()
                .w_full()
                .gap(7.0)
                .child(note(t, "test_patch"))
                .child(code(t, or_none(&p.test_patch)))
                .child(note(t, "code_patch"))
                .child(code(t, or_none(&p.code_patch)))
        },
    ))
}

fn preflight_view(t: &Theme, c: &Preflight) -> Vec<El> {
    let yes = |on: bool| if on { "yes" } else { "no" };
    let about = match &*c.execution_mode {
        "docker_isolated" => {
            "Docker is available; untrusted code can run in an isolated container."
        }
        "remote_sandbox_api" => {
            "Experimental remote sandbox API backend is selected. Pre-flight validates metadata only; verify sandbox configuration before executing untrusted code."
        }
        _ => {
            "Docker is unavailable. Pre-flight validates metadata only; built-in deterministic verifiers are used and untrusted code is not executed on the host."
        }
    };
    let mut out = vec![
        facts(
            t,
            [
                widgets::pill(
                    if c.ready { "ready" } else { "not ready" },
                    if c.ready { t.good } else { t.bad },
                ),
                parts::tag(t, logic::execution_mode(&c.execution_mode).to_string()),
                figure(
                    t,
                    format!(
                        "commit {}",
                        if c.commit_valid { "valid" } else { "invalid" }
                    ),
                ),
                figure(
                    t,
                    format!(
                        "verify command {}",
                        if c.verify_cmd_configured {
                            "configured"
                        } else {
                            "missing"
                        }
                    ),
                ),
            ],
        ),
        note(t, about),
        note(
            t,
            format!(
                "Executes untrusted code on host: {} · repo available: {} · docker available: {}",
                yes(c.executes_untrusted_code_on_host),
                yes(c.repo_available),
                yes(c.docker_available)
            ),
        ),
    ];
    if !c.commit_error.is_empty() {
        out.push(note(t, format!("Commit error: {}", c.commit_error)));
    }
    if !c.docker_error.is_empty() {
        out.push(note(t, format!("Docker note: {}", c.docker_error)));
    }
    out.extend(c.notes.iter().map(|n| parts::bullet(t, &**n)));
    out
}
