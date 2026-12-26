//! The rules of the page, without any drawing: which models can run, what a
//! run costs at most, who won, and how names are written.

use std::collections::{HashMap, HashSet};

use px_ui::fmt;
use serde_json::{Value, json};

use crate::data::{
    Answer, Bench, BenchDetail, Harness, HiddenTest, Providers, RunRow, RunTask, Task,
};

// ---- Names ----

const HARNESSES: [(&str, &str); 6] = [
    ("claude-code", "Claude Code"),
    ("antigravity", "Antigravity"),
    ("opencode", "OpenCode"),
    ("codex", "Codex"),
    ("vibe", "Vibe"),
    ("gemini-cli", "Gemini CLI"),
];

/// "claude-code:claude-opus-5-5" is a model inside a coding agent: its id and
/// name, and the model.
pub fn harness_of(model: &str) -> Option<(&'static str, &'static str, &str)> {
    let (id, rest) = model.split_once(':')?;
    HARNESSES
        .iter()
        .find(|h| h.0 == id)
        .map(|h| (h.0, h.1, rest))
}

pub fn bare_model(model: &str) -> &str {
    let name = harness_of(model).map_or(model, |h| h.2);
    name.rsplit('/').next().unwrap_or(name)
}

pub fn short_model(model: &str) -> String {
    let name = bare_model(model);
    match harness_of(model) {
        None => name.into(),
        Some((id, agent, _)) => {
            let name = if id == "claude-code" {
                name.strip_prefix("claude-").unwrap_or(name)
            } else {
                name
            };
            format!("{agent} {name}")
        }
    }
}

pub fn display_model(model: &str) -> &str {
    model
        .strip_prefix("accounts/fireworks/models/")
        .unwrap_or(model)
}

pub fn origin_label(origin: &str) -> String {
    match origin {
        "python_exec" => "Python tests".into(),
        "synthetic" => "General tasks".into(),
        "derived" => "Based on your history".into(),
        "reconstructed" => "From a commit".into(),
        "imported" => "Imported".into(),
        other => other.replace('_', " "),
    }
}

/// Text that other programs wrote with HTML entities and backticks.
pub fn heading_text(text: &str) -> String {
    let mut out = text.to_string();
    for (from, to) in [
        ("&lt;", "<"),
        ("&gt;", ">"),
        ("&quot;", "\""),
        ("&#39;", "'"),
        ("&apos;", "'"),
        ("&amp;", "&"),
        ("`", ""),
    ] {
        if out.contains(from) {
            out = out.replace(from, to);
        }
    }
    out.trim().into()
}

/// "6 attempt(s)" becomes "6 attempts", ">= 3" becomes "at least 3".
pub fn plain_text(text: &str) -> String {
    let text = text.replace('`', "");
    let mut out = String::with_capacity(text.len());
    let mut rest = &*text;
    loop {
        let next = ["(es)", "(s)", ">="]
            .iter()
            .filter_map(|w| rest.find(w).map(|at| (at, *w)))
            .min();
        let Some((at, mark)) = next else { break };
        out.push_str(&rest[..at]);
        rest = &rest[at + mark.len()..];
        if mark == ">=" {
            let number = rest.trim_start();
            if number.starts_with(|c: char| c.is_ascii_digit()) {
                out.push_str("at least ");
                rest = number;
            } else {
                out.push_str(mark);
            }
            continue;
        }
        let word_at = out
            .rfind(|c: char| !c.is_ascii_alphabetic())
            .map_or(0, |i| i + 1);
        let word = out[word_at..].to_string();
        if word.is_empty() {
            out.push_str(mark);
            continue;
        }
        let before = out[..word_at].strip_suffix(' ').unwrap_or("");
        let digits = before
            .rfind(|c: char| !c.is_ascii_digit())
            .map_or(0, |i| i + 1);
        if before[digits..].parse::<i64>() != Ok(1) {
            let needs_e = ["s", "x", "ch", "sh"].iter().any(|end| word.ends_with(end));
            out.push_str(if needs_e { "es" } else { "s" });
        }
    }
    out.push_str(rest);
    out
}

/// The part of a command that says what it does. The tooltip has all of it.
pub fn short_command(command: &str) -> String {
    let text = command.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return "—".into();
    }
    let clean = |part: &str| {
        let part = part.split('|').next().unwrap_or("");
        let part = part.split("2>&1").next().unwrap_or("");
        part.trim_start_matches([' ', '\'', '"', '`', '('])
            .trim_end_matches([' ', '\'', '"', '`', ')'])
            .to_string()
    };
    let is_setup = |part: &str| {
        let lower = part.to_lowercase();
        let first = lower.split(' ').next().unwrap_or("");
        let assigns = part
            .trim_start_matches('$')
            .split_once('=')
            .is_some_and(|(name, _)| {
                !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_')
            });
        (lower.contains(' ')
            && ["cd", "call", "set", "export", "echo", "git", "source"].contains(&first))
            || lower.contains("vcvars")
            || assigns
    };
    let joined = text.replace("&&", "\n").replace(';', "\n");
    let parts: Vec<String> = joined
        .split('\n')
        .map(clean)
        .filter(|p| !p.is_empty() && !is_setup(p))
        .collect();
    let checks = |part: &&String| {
        part.to_lowercase()
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|w| ["test", "pytest", "check", "build", "lint", "clippy"].contains(&w))
    };
    parts
        .iter()
        .find(checks)
        .or(parts.first())
        .cloned()
        .unwrap_or(text)
}

pub fn small_usd(value: f64) -> String {
    match value {
        0.0 => "$0".into(),
        v if v >= 1.0 => fmt::usd(v),
        v if v < 0.01 => format!("${v:.4}"),
        v => format!("${v:.3}"),
    }
}

pub fn cost_per_pass(value: Option<f64>) -> String {
    fmt::or_dash(value, |v| {
        if v.abs() < 0.10 {
            format!("${v:.4}")
        } else {
            fmt::usd(v)
        }
    })
}

pub fn percent_1(share: Option<f64>) -> String {
    fmt::or_dash(share, |s| format!("{:.1}%", s * 100.0))
}

pub fn status_label(status: &str) -> &str {
    match status {
        "budget_exhausted" => "budget exhausted",
        "provider_failure" => "provider failure",
        "partially_completed" => "done, some answers missing",
        "" => "—",
        other => other,
    }
}

pub fn is_running(status: &str) -> bool {
    matches!(status, "queued" | "running")
}

pub fn is_finished(status: &str) -> bool {
    matches!(
        status,
        "completed"
            | "budget_exhausted"
            | "provider_failure"
            | "partially_completed"
            | "cancelled"
            | "failed"
    )
}

pub fn execution_mode(mode: &str) -> &str {
    match mode {
        "remote_sandbox_api" => "Experimental remote sandbox API",
        "docker_isolated" => "Docker isolated",
        "built_in_verifiers_only" => "Built-in verifier mode",
        "local_worktree_isolated" => "Local worktree isolated",
        "disabled" => "Disabled",
        "" => "unknown",
        other => other,
    }
}

// ---- Models ----

fn is_blocked(model: &str) -> bool {
    let lower = model.trim().to_lowercase();
    [
        "",
        "auto",
        "unknown",
        "default",
        "<synthetic>",
        "none",
        "null",
        "n/a",
        "unconfigured",
        "gemini-4-hydrogen",
    ]
    .contains(&&*lower)
        || lower.starts_with("gemini-4-hydrogen-")
        || lower.contains("space-bunny-free")
}

fn is_fireworks(model: &str) -> bool {
    let lower = model.trim().to_lowercase();
    let known = [
        "qwen4-max",
        "kimi-k3.1-pro",
        "glm-5.3",
        "glm-5.3-flash",
        "qwen3.8-max",
        "deepseek-v4p1-flash-1214",
    ];
    let makers = [
        "deepseek", "qwen", "llama", "kimi", "moonshot", "glm", "zhipu", "minimax", "mistral",
        "mixtral",
    ];
    !is_blocked(model)
        && (lower.contains("fireworks")
            || known.contains(&&*lower)
            || (makers.iter().any(|m| lower.starts_with(m))
                && lower
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c))))
}

pub fn is_valid_model(model: &str, fireworks: bool) -> bool {
    let model = model.trim();
    let made_of = |text: &str, extra: &str| {
        !text.is_empty()
            && text
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || extra.contains(c))
    };
    if model == "auto" {
        return fireworks;
    }
    if let Some((_, _, rest)) = harness_of(model) {
        return made_of(rest, "_./:@#[]-");
    }
    if is_blocked(model) {
        return false;
    }
    is_fireworks(model)
        || model
            .split_once('/')
            .is_some_and(|(maker, name)| made_of(maker, "._-") && made_of(name, "._/-"))
}

const OPENROUTER: [(&str, &str); 5] = [
    ("anthropic/claude-sonnet-5.5", "Claude Sonnet 5.5"),
    ("anthropic/claude-opus-5.5", "Claude Opus 5.5"),
    ("openai/gpt-5.6-luna", "GPT-5.6 Luna"),
    ("google/gemini-3.8-flash", "Gemini 3.8 Flash"),
    ("deepseek/deepseek-chat", "DeepSeek Chat"),
];

/// One model that can be picked, with the words beside its name.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Choice {
    pub id: String,
    pub hint: String,
    pub label: String,
}

/// Every model that can be picked: those of the agents first, then those of
/// the connected providers, then those that the user added.
pub fn model_pool(
    harnesses: &[Harness],
    providers: &Providers,
    added: &[String],
    configured: &str,
) -> Vec<Choice> {
    let mut pool: Vec<Choice> = Vec::new();
    let mut add = |id: &str, hint: String, label: &str| {
        let id = id.trim();
        if !id.is_empty() && !pool.iter().any(|c| c.id == id) {
            pool.push(Choice {
                id: id.into(),
                hint,
                label: label.into(),
            });
        }
    };
    for model in harnesses.iter().flat_map(|h| &h.models) {
        let hint = if model.sessions > 0 {
            fmt::count(model.sessions, "session") + " in 90 days"
        } else {
            String::new()
        };
        add(&model.id, hint, "");
    }
    let fireworks = providers.fireworks_configured;
    let listed = |provider: &str| {
        providers
            .curated_models
            .iter()
            .filter(move |m| m.provider == provider)
            .collect::<Vec<_>>()
    };
    for m in listed("fireworks") {
        if is_valid_model(&m.id, fireworks) {
            add(&m.id, m.label.clone(), &m.label);
        }
    }
    if providers.openrouter_configured {
        let models = listed("openrouter");
        if models.is_empty() {
            for (id, label) in OPENROUTER {
                add(id, String::new(), label);
            }
        }
        for m in models {
            if is_valid_model(&m.id, fireworks) {
                add(&m.id, m.label.clone(), &m.label);
            }
        }
    }
    for id in added {
        if is_valid_model(id, fireworks) {
            add(id, String::new(), "");
        }
    }
    if fireworks && is_fireworks(configured) {
        add(configured, String::new(), "");
    }
    pool
}

/// What is picked before the user picks: the model used most in each agent,
/// at most three, or else a router, a cheap model and a strong one.
pub fn first_models(harnesses: &[Harness], pool: &[Choice]) -> Vec<String> {
    let mut first: Vec<String> = HARNESSES
        .iter()
        .filter_map(|(id, _)| {
            harnesses
                .iter()
                .find(|h| h.id == *id)?
                .models
                .first()
                .map(|m| m.id.clone())
        })
        .take(3)
        .collect();
    if first.len() == 1 {
        first.extend(
            harnesses[0]
                .models
                .iter()
                .skip(1)
                .take(2)
                .map(|m| m.id.clone()),
        );
    }
    if !first.is_empty() {
        return first;
    }
    let known: Vec<String> = [
        "auto",
        "accounts/fireworks/models/glm-5p3-flash",
        "accounts/fireworks/models/glm-5p3",
    ]
    .iter()
    .filter(|id| pool.iter().any(|c| c.id == **id))
    .map(|id| id.to_string())
    .collect();
    if known.is_empty() {
        pool.iter().take(2).map(|c| c.id.clone()).collect()
    } else {
        known
    }
}

pub fn matches(choice: &Choice, query: &str) -> bool {
    query.is_empty()
        || choice.id.to_lowercase().contains(query)
        || choice.label.to_lowercase().contains(query)
}

/// Enter in the search field: the ids to add, or why nothing is added.
/// `None` when more than one model matches.
pub fn models_to_add(
    typed: &str,
    pool: &[Choice],
    fireworks: bool,
) -> Result<Option<Vec<String>>, &'static str> {
    let query = typed.trim().to_lowercase();
    let found: Vec<&Choice> = pool.iter().filter(|c| matches(c, &query)).collect();
    let ids: Vec<String> = if found.len() == 1 {
        vec![found[0].id.clone()]
    } else {
        typed
            .split(',')
            .map(str::trim)
            .filter(|m| is_valid_model(m, fireworks))
            .map(String::from)
            .collect()
    };
    if !ids.is_empty() && (found.len() <= 1 || typed.contains('/')) {
        return Ok(Some(ids));
    }
    if found.len() > 1 {
        return Ok(None);
    }
    Err(
        "No model has this name. Paste its full id, such as accounts/fireworks/models/… or provider/model.",
    )
}

// ---- Starting a run ----

/// Ready-made task sets. They are created on first use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Tasks {
    #[default]
    Python,
    Hard,
    Set(i64),
}

pub const PRESETS: [(Tasks, &str, &str, i64); 2] = [
    (
        Tasks::Python,
        "Quick Python tests",
        "5 small tasks, done in a minute or two",
        5,
    ),
    (
        Tasks::Hard,
        "Hard Python tests",
        "6 demanding tasks that separate models. Takes minutes",
        6,
    ),
];

pub fn set_of(tasks: Tasks, benches: &[Bench]) -> Option<&Bench> {
    benches.iter().find(|b| match tasks {
        Tasks::Python => b.origin == "python_exec",
        Tasks::Hard => b.name == "Hard Python tests",
        Tasks::Set(id) => b.id == id,
    })
}

/// The card of a task set: a preset when the set is one.
pub fn tasks_of(id: i64, benches: &[Bench]) -> Tasks {
    PRESETS
        .iter()
        .map(|p| p.0)
        .find(|p| set_of(*p, benches).is_some_and(|b| b.id == id))
        .unwrap_or(Tasks::Set(id))
}

/// Key, title and note of each card. Presets come first.
pub fn task_cards(benches: &[Bench]) -> Vec<(Tasks, String, String)> {
    let made: Vec<i64> = PRESETS
        .iter()
        .filter_map(|p| set_of(p.0, benches).map(|b| b.id))
        .collect();
    let presets = PRESETS
        .iter()
        .map(|p| (p.0, p.1.to_string(), p.2.to_string()));
    let others = benches.iter().filter(|b| !made.contains(&b.id)).map(|b| {
        (
            Tasks::Set(b.id),
            heading_text(&b.name),
            format!(
                "{} · {}",
                fmt::count(b.task_count, "task"),
                origin_label(&b.origin)
            ),
        )
    });
    presets.chain(others).collect()
}

pub fn runs_code(tests: &[HiddenTest]) -> bool {
    tests
        .iter()
        .any(|h| matches!(&*h.verification_type, "git_patch_test" | "python_exec"))
}

pub fn runs_python(tests: &[HiddenTest]) -> bool {
    tests
        .iter()
        .any(|h| h.verification_type.eq_ignore_ascii_case("python_exec"))
}

/// Whether the test starts programs on this computer, so that the user must
/// allow it first.
pub fn needs_local_exec(
    tasks: Tasks,
    models: &[String],
    detail: Option<&BenchDetail>,
    benches: &[Bench],
) -> bool {
    if !matches!(tasks, Tasks::Set(_)) || models.iter().any(|m| harness_of(m).is_some()) {
        return true;
    }
    match detail {
        Some(detail) => runs_code(&detail.hidden_tests),
        None => set_of(tasks, benches).is_some_and(|b| b.has_executable_tasks),
    }
}

/// What a press of "Run test" does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Press {
    Nothing,
    AskFirst,
    Go,
}

pub fn press(busy: bool, scanning: bool, needs_exec: bool, allowed: bool) -> Press {
    if busy || scanning {
        Press::Nothing
    } else if needs_exec && !allowed {
        Press::AskFirst
    } else {
        Press::Go
    }
}

/// What the run step knows, for the line beside its button.
#[derive(Clone, Copy, Debug, Default)]
pub struct Plan {
    pub scanning: bool,
    pub looking: bool,
    pub any_provider: bool,
    pub tasks: i64,
    pub models: usize,
    pub attempts: i64,
    pub context: bool,
    pub limit: Option<f64>,
}

/// Why a run cannot start, or how much it asks for.
pub fn run_summary(p: &Plan) -> String {
    if p.scanning {
        return "Palinex is reading your history. You can run a test when it is done.".into();
    }
    if !p.any_provider {
        return if p.looking {
            "Looking for coding agents…"
        } else {
            "Choose an agent or connect a provider in step 2 first."
        }
        .into();
    }
    if p.models == 0 {
        return "Choose at least one agent or model.".into();
    }
    let requests = p.tasks * p.models as i64 * p.attempts.max(1) * if p.context { 2 } else { 1 };
    let limit = p.limit.filter(|l| *l > 0.0).map_or_else(
        || "no cost limit".into(),
        |l| format!("stops at {}", fmt::usd(l)),
    );
    format!("{} · {limit}", fmt::count(requests, "request"))
}

/// The settings of a run. An empty field falls back as in the original page.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    pub attempts: Option<f64>,
    pub limit: Option<f64>,
    pub longest: Option<f64>,
    pub at_once: Option<f64>,
    pub turns: Option<f64>,
    pub agentic: bool,
    pub drafts: bool,
    pub allow_exec: bool,
}

/// `artifact`: test this context file. `None`: compare models.
pub fn run_body(set: i64, models: &[String], artifact: Option<i64>, s: &Settings) -> Value {
    let whole = |v: Option<f64>, or: i64| {
        v.map(|v| v.round() as i64)
            .filter(|v| *v != 0)
            .unwrap_or(or)
    };
    let mut body = json!({
        "benchmark_id": set, "models": models, "attempts_per_task": whole(s.attempts, 1), "concurrency": whole(s.at_once, 2),
        "max_output_tokens": whole(s.longest, 2048), "spend_limit_usd": s.limit.filter(|l| *l > 0.0), "allow_local_exec": s.allow_exec,
    });
    match artifact {
        Some(id) => body["artifact_id"] = json!(id),
        None => {
            body["execution_mode"] = json!(if s.agentic { "agentic" } else { "patch" });
            body["max_turns"] = json!(whole(s.turns, 8));
            body["allow_draft_experimental"] = json!(s.drafts);
        }
    }
    body
}

// ---- Results of a run ----

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Figure {
    pub value: Option<f64>,
    pub best: bool,
    /// The length of the bar, 0 to 1.
    pub share: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelSummary {
    pub model: String,
    pub runs: i64,
    pub passed: i64,
    pub errors: i64,
    pub rate: Figure,
    /// No value means that the price is not known.
    pub cost: Figure,
    pub seconds: Figure,
    /// The models that a router chose, most used first.
    pub served: String,
}

pub fn model_summary(run: &RunRow, results: &[Answer]) -> Vec<ModelSummary> {
    let last = |name: &str| name.rsplit('/').next().unwrap_or(name).to_string();
    let mut list: Vec<ModelSummary> = run
        .models
        .iter()
        .map(|model| {
            let rows: Vec<&Answer> = results.iter().filter(|r| r.model == *model).collect();
            let count = |status: &str| rows.iter().filter(|r| r.status == status).count() as i64;
            let mut times: Vec<f64> = rows
                .iter()
                .filter(|r| r.status != "error")
                .map(|r| r.latency_ms)
                .collect();
            times.sort_by(f64::total_cmp);
            let mut served: Vec<(String, i64)> = Vec::new();
            for name in rows
                .iter()
                .map(|r| last(&r.served_model))
                .filter(|n| !n.is_empty() && *n != last(model))
            {
                match served.iter_mut().find(|s| s.0 == name) {
                    Some(s) => s.1 += 1,
                    None => served.push((name, 1)),
                }
            }
            served.sort_by_key(|s| -s.1);
            let (runs, passed) = (rows.len() as i64, count("passed"));
            let plain = |value| Figure {
                value,
                best: false,
                share: 0.0,
            };
            ModelSummary {
                model: model.clone(),
                runs,
                passed,
                errors: count("error"),
                rate: plain((runs > 0).then(|| passed as f64 / runs as f64)),
                cost: plain(
                    rows.iter()
                        .any(|r| r.cost_usd > 0.0)
                        .then(|| rows.iter().map(|r| r.cost_usd).sum()),
                ),
                seconds: plain(
                    (!times.is_empty())
                        .then(|| (times[(times.len() - 1) / 2] + times[times.len() / 2]) / 2000.0),
                ),
                served: served
                    .iter()
                    .map(|(name, n)| format!("{name} ×{n}"))
                    .collect::<Vec<_>>()
                    .join(", "),
            }
        })
        .collect();
    mark(&mut list, |m| &mut m.rate, true);
    mark(&mut list, |m| &mut m.cost, false);
    mark(&mut list, |m| &mut m.seconds, false);
    list
}

/// Bars are relative to the largest value. The best value stands out when
/// there is something to compare.
fn mark(
    list: &mut [ModelSummary],
    figure: fn(&mut ModelSummary) -> &mut Figure,
    more_is_better: bool,
) {
    let known: Vec<f64> = list.iter_mut().filter_map(|m| figure(m).value).collect();
    let top = known.iter().copied().fold(0.0, f64::max);
    let best = if more_is_better {
        top
    } else {
        known.iter().copied().fold(f64::INFINITY, f64::min)
    };
    let full = if more_is_better { 1.0 } else { top };
    for m in list {
        let f = figure(m);
        let value = f.value.unwrap_or(0.0);
        f.share = if full > 0.0 {
            (value / full) as f32
        } else {
            0.0
        };
        f.best = known.len() > 1 && f.value == Some(best) && (!more_is_better || best > 0.0);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Square {
    Pending,
    Running,
    Passed,
    Failed,
}

/// The answers of one model while the test runs, one square each.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lane {
    pub model: String,
    pub squares: Vec<Square>,
    pub passed: i64,
    pub cost: f64,
}

pub fn race_lanes(run: &RunRow, tasks: &[RunTask], results: &[Answer]) -> Vec<Lane> {
    if !is_running(&run.status) {
        return Vec::new();
    }
    let attempts = run.attempts_per_task.max(1);
    let done: HashMap<(i64, &str, i64), &Answer> = results
        .iter()
        .map(|r| ((r.task_id, &*r.model, r.attempt), r))
        .collect();
    // Requests start in a fixed order, so the first open ones are running.
    let mut active = HashSet::new();
    'all: for task in tasks {
        for model in &run.models {
            for n in 1..=attempts {
                if active.len() as i64 >= run.concurrency.max(1) {
                    break 'all;
                }
                let id = (task.id, &**model, n);
                if !done.contains_key(&id) {
                    active.insert(id);
                }
            }
        }
    }
    run.models
        .iter()
        .map(|model| {
            let mut lane = Lane {
                model: model.clone(),
                ..Lane::default()
            };
            for task in tasks {
                for n in 1..=attempts {
                    let id = (task.id, &**model, n);
                    lane.squares.push(match done.get(&id) {
                        Some(row) => {
                            lane.cost += row.cost_usd;
                            if row.status == "passed" {
                                lane.passed += 1;
                                Square::Passed
                            } else {
                                Square::Failed
                            }
                        }
                        None if active.contains(&id) => Square::Running,
                        None => Square::Pending,
                    });
                }
            }
            lane
        })
        .collect()
}

/// One plain sentence about who won. It claims only what the rows show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Verdict {
    pub headline: String,
    pub detail: String,
    pub note: String,
    pub pick: String,
}

/// "Provider error: Reason" becomes "Reason".
fn without_prefix(error: &str) -> &str {
    match error.split_once(": ") {
        Some((front, rest))
            if !front.is_empty()
                && front
                    .chars()
                    .all(|c| c.is_alphanumeric() || c == '_' || c == ' ')
                && rest.starts_with(|c: char| c.is_ascii_uppercase()) =>
        {
            rest
        }
        _ => error,
    }
}

fn times(a: f64, b: f64) -> String {
    if a / b >= 10.0 {
        format!("{:.0}", a / b)
    } else {
        format!("{:.1}", a / b)
    }
}

pub fn verdict(
    run: &RunRow,
    tasks: &[RunTask],
    results: &[Answer],
    summary: &[ModelSummary],
) -> Verdict {
    if is_running(&run.status) {
        return Verdict::default();
    }
    let say = |headline: &str, detail: &str, note: &str| Verdict {
        headline: headline.into(),
        detail: detail.into(),
        note: note.into(),
        pick: String::new(),
    };
    let all: Vec<&ModelSummary> = summary.iter().filter(|m| m.runs > 0).collect();
    if all.is_empty() {
        return say("This run has no answers.", "", "");
    }
    let error_of = |model: Option<&str>| {
        results
            .iter()
            .find(|r| !r.error_message.is_empty() && model.is_none_or(|m| r.model == m))
            .map_or("", |r| &*r.error_message)
    };
    // A model that never answered is not a bad model. Say why, and compare the others.
    let (silent, rows): (Vec<&ModelSummary>, Vec<&ModelSummary>) =
        all.iter().partition(|m| m.errors == m.runs);
    if rows.is_empty() {
        return say("No model gave a complete answer.", error_of(None), "");
    }
    let name = |m: &ModelSummary| short_model(&m.model);
    let mut notes: Vec<String> = silent
        .iter()
        .map(|m| {
            let error = error_of(Some(&m.model));
            let reason = if error.contains("finish_reason=length") {
                "Every answer was cut off."
            } else {
                without_prefix(error)
            };
            name(m)
                + " gave no answer"
                + &if reason.is_empty() {
                    ".".to_string()
                } else {
                    format!(": {reason}")
                }
        })
        .collect();
    let score = |m: &ModelSummary| format!("{} of {}", m.passed, m.runs);
    let rate = |m: &ModelSummary| m.rate.value.unwrap_or(0.0);
    let cost = |m: &ModelSummary| m.cost.value.unwrap_or(0.0);
    let seconds = |m: &ModelSummary| m.seconds.value.unwrap_or(0.0);
    let uneven = rows.iter().any(|m| m.runs != rows[0].runs) || all.len() < run.models.len();
    if run.status == "failed" {
        notes.push("This test broke off because of an error. Run it again.".into());
    } else if uneven || run.status == "budget_exhausted" {
        notes.push("The test stopped early, so the models did not all do the same tasks.".into());
    }
    if rows.iter().any(|m| harness_of(&m.model).is_some()) {
        notes.push("The cost of an agent is the list price of the API. With a subscription you do not pay it.".into());
    }
    if rows[0].runs < 30 {
        let (tasks, attempts) = (
            fmt::count(tasks.len() as i64, "task"),
            fmt::count(run.attempts_per_task.max(1), "attempt"),
        );
        notes.push(format!(
            "Small test: {tasks}, {attempts} each. A gap of one or two answers can be chance."
        ));
    }
    let note = notes.join(" ");
    if let [only] = rows[..] {
        return say(
            &format!("{} passed {}.", name(only), score(only)),
            "Add a second model to compare.",
            &note,
        );
    }
    let top = rows.iter().map(|m| rate(m)).fold(0.0, f64::max);
    if top == 0.0 {
        return say(
            "No model passed a task.",
            "The tasks may be too hard, or their check may be wrong.",
            &note,
        );
    }
    let leaders: Vec<&ModelSummary> = rows.iter().copied().filter(|m| rate(m) == top).collect();
    let priced = rows.iter().all(|m| m.cost.value.is_some());
    let mut order = leaders.clone();
    order.sort_by(|a, b| {
        if priced {
            cost(a).total_cmp(&cost(b))
        } else {
            std::cmp::Ordering::Equal
        }
        .then(seconds(a).total_cmp(&seconds(b)))
    });
    let pick = order[0];
    let is_pick = |m: &ModelSummary| std::ptr::eq(m, pick);
    let headline = if leaders.len() == 1 {
        let cheapest = priced && rows.iter().all(|m| is_pick(m) || cost(m) > cost(pick));
        format!(
            "{} did best: {} passed{}",
            name(pick),
            score(pick),
            if cheapest {
                ", at the lowest cost."
            } else {
                "."
            }
        )
    } else {
        let everyone = leaders.len() == rows.len();
        let who = if everyone {
            "All models scored the same".into()
        } else if leaders.len() > 2 {
            format!("{} of {} share the top score", leaders.len(), rows.len())
        } else {
            leaders
                .iter()
                .map(|m| name(m))
                .collect::<Vec<_>>()
                .join(" and ")
                + " share the top score"
        };
        let why = if priced {
            " cost the least"
        } else {
            " was the fastest"
        };
        format!(
            "{who} ({}). {}{why}{}",
            score(pick),
            name(pick),
            if everyone || !priced {
                "."
            } else {
                " of them."
            }
        )
    };
    let mut details: Vec<String> = Vec::new();
    let fastest = rows
        .iter()
        .copied()
        .filter(|m| m.seconds.value.is_some())
        .min_by(|a, b| seconds(a).total_cmp(&seconds(b)));
    match fastest {
        Some(m) if is_pick(m) => details.push("It was also the fastest.".into()),
        Some(m) => {
            let dearer = priced && cost(pick) > 0.0 && cost(m) / cost(pick) >= 1.5;
            let end = if dearer {
                format!(" and cost {} times as much.", times(cost(m), cost(pick)))
            } else {
                ".".into()
            };
            details.push(format!(
                "{} was the fastest: {:.1} s for a typical answer, against {:.1} s. It passed {}{end}",
                name(m), seconds(m), seconds(pick), score(m),
            ));
        }
        None => {}
    }
    // The winner can be an expensive one. Say so.
    let cheapest_of = |fits: &dyn Fn(&ModelSummary) -> bool| {
        rows.iter()
            .copied()
            .filter(|m| priced && cost(m) > 0.0 && fits(m))
            .min_by(|a, b| cost(a).total_cmp(&cost(b)))
    };
    let close = cheapest_of(&|m| {
        !is_pick(m)
            && m.runs == pick.runs
            && m.passed >= pick.passed - 1
            && cost(pick) / cost(m) >= 1.5
    });
    if let Some(m) = close {
        details.insert(
            0,
            format!(
                "{} came close with {}, for {} times less money.",
                name(m),
                score(m),
                times(cost(pick), cost(m))
            ),
        );
    } else if let Some(m) =
        cheapest_of(&|_| true).filter(|m| !is_pick(m) && cost(pick) / cost(m) >= 1.5)
    {
        details.push(format!(
            "{} cost {} times as much as {}, which passed {}.",
            name(pick),
            times(cost(pick), cost(m)),
            name(m),
            score(m)
        ));
    }
    Verdict {
        headline,
        detail: details.join(" "),
        note,
        pick: pick.model.clone(),
    }
}

/// The newest run that compares something, or else the newest with answers.
pub fn run_to_show(runs: &[RunRow]) -> Option<&RunRow> {
    let done = || {
        runs.iter()
            .filter(|r| is_finished(&r.status) && r.completed_requests > 0)
    };
    done()
        .find(|r| r.models.len() > 1)
        .or_else(|| done().next())
}

// ---- Task sets ----

const MANIFEST: &str = "GENERATION_MANIFEST_JSON:";

/// The description without the data that the generator keeps in it.
pub fn description(raw: &str) -> String {
    raw.split(MANIFEST).next().unwrap_or("").trim().replace(
        "Executable Python stdlib capability benchmark (capability_executable); separate from structured JSON reasoning suites.",
        "Five small Python tasks. Unit tests check every answer.",
    )
}

/// Why these tasks: from the description, or from the first task that says so.
pub fn manifest(detail: &BenchDetail) -> Option<Value> {
    let told = detail
        .benchmark
        .description
        .split_once(MANIFEST)
        .and_then(|(_, m)| serde_json::from_str::<Value>(m.trim()).ok());
    told.filter(Value::is_object).or_else(|| {
        let of = |t: &Task| {
            Some(
                hidden(detail, t.id)?
                    .verification_spec_json
                    .0
                    .get("why_generated")?
                    .clone(),
            )
        };
        detail
            .tasks
            .iter()
            .find_map(|t| of(t).filter(Value::is_object))
    })
}

pub fn hidden(detail: &BenchDetail, task: i64) -> Option<&HiddenTest> {
    detail.hidden_tests.iter().find(|h| h.task_id == task)
}

/// "How a set checks its answers", in three words.
pub fn capability(bench: &Bench, tests: &[HiddenTest]) -> &'static str {
    let about = format!(
        "{} {} {} {}",
        bench.name, bench.description, bench.origin, bench.language
    )
    .to_lowercase();
    let python = [
        "capability_executable",
        "python_exec",
        "executable python",
        "python executable",
    ]
    .iter()
    .any(|w| about.contains(w));
    let type_has = |word: &str| {
        tests
            .iter()
            .any(|h| h.verification_type.to_lowercase().contains(word))
    };
    if python || type_has("python") {
        return "Runs Python tests";
    }
    if type_has("git_patch_test")
        || about.contains("git_patch_test")
        || about.contains("executable patch")
    {
        return "Runs your project tests";
    }
    if bench.has_executable_tasks {
        "Runs real tests"
    } else {
        "Compares the answer"
    }
}

pub fn validation_issues(report: &Value) -> Vec<String> {
    let mut issues: Vec<String> = Vec::new();
    let mut add = |text: String| {
        let text = text.trim().to_string();
        if !text.is_empty() && !issues.contains(&text) {
            issues.push(text);
        }
    };
    let list = |name: &str| {
        report
            .get(name)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    for error in list("errors") {
        add(text_of(&error));
    }
    for check in list("checks")
        .iter()
        .filter(|c| c.get("passed") == Some(&Value::Bool(false)))
    {
        let name = check.get("name").and_then(Value::as_str).unwrap_or("check");
        let details = check.get("details").map(text_of).unwrap_or_default();
        add(if details.trim().is_empty() {
            format!("{name} failed")
        } else {
            format!("{name}: {}", details.trim())
        });
    }
    for finding in list("leakage_findings") {
        add(format!("Leakage: {}", text_of(&finding)));
    }
    issues
}

pub fn text_of(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// "key 40% · other 25%", largest first.
pub fn weights(value: Option<&Value>, write: impl Fn(&str, f64) -> String) -> Option<String> {
    let mut entries: Vec<(&String, f64)> = value?
        .as_object()?
        .iter()
        .filter_map(|(k, v)| Some((k, v.as_f64()?)))
        .filter(|e| e.1 > 0.0)
        .collect();
    entries.sort_by(|a, b| b.1.total_cmp(&a.1));
    (!entries.is_empty()).then(|| {
        entries
            .iter()
            .map(|(k, v)| write(k, *v))
            .collect::<Vec<_>>()
            .join(" · ")
    })
}

pub fn evidence(manifest: &Value) -> Vec<String> {
    let mut reasons: Vec<String> = manifest
        .get("evidence_summary")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|v| text_of(v).trim().to_string())
                .filter(|t| !t.is_empty())
                .collect()
        })
        .unwrap_or_default();
    for (key, needle, label) in [
        (
            "duplicate_boost",
            "duplicate",
            "Duplicate-record stress boost active",
        ),
        (
            "missing_field_boost",
            "missing-field",
            "Missing-field stress boost active",
        ),
        (
            "boundary_boost",
            "boundary",
            "Boundary-condition stress boost active",
        ),
        ("falsy_boost", "falsy", "Falsy-value stress boost active"),
    ] {
        let on = manifest
            .get("stress_params")
            .and_then(|s| s.get(key))
            .is_some_and(|v| {
                v.as_bool()
                    .unwrap_or_else(|| v.as_f64().is_some_and(|n| n != 0.0))
            });
        if on && !reasons.iter().any(|r| r.to_lowercase().contains(needle)) {
            reasons.push(label.into());
        }
    }
    reasons
}

/// The fields of one task that the editor can change.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Edited {
    pub title: String,
    pub category: String,
    pub difficulty: String,
    pub prompt: String,
    pub constraints: String,
}

pub fn constraints(task: &Task) -> Vec<String> {
    task.constraints_json
        .0
        .as_array()
        .map(|a| a.iter().map(text_of).collect())
        .unwrap_or_default()
}

/// A whole task set for `/api/benchmarks/import`, with the edits in it.
pub fn edited_set(detail: &BenchDetail, edits: &HashMap<i64, Edited>) -> Value {
    let or_null = |text: &str| {
        if text.trim().is_empty() {
            Value::Null
        } else {
            json!(text.trim())
        }
    };
    let or = |text: &str, old: &str| {
        if text.is_empty() {
            old.to_string()
        } else {
            text.to_string()
        }
    };
    let bench = &detail.benchmark;
    let tasks: Vec<Value> = detail.tasks.iter().map(|t| {
        let e = edits.get(&t.id).cloned().unwrap_or_default();
        let rules: Vec<&str> = e.constraints.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        json!({
            "task_ref": t.id.to_string(), "title": or(&e.title, &t.title), "category": or_null(&e.category), "difficulty": or_null(&e.difficulty),
            "origin": or(&t.origin, &bench.origin), "source_session_id": t.source_session_id, "prompt": or(&e.prompt, &t.prompt),
            "starter_code": if t.starter_code.is_empty() { Value::Null } else { json!(t.starter_code) }, "constraints": rules,
        })
    }).collect();
    let tests: Vec<Value> = detail.tasks.iter().filter_map(|t| {
        let h = hidden(detail, t.id)?;
        let spec = if h.verification_spec_json.0.is_null() { json!({}) } else { h.verification_spec_json.0.clone() };
        Some(json!({
            "task_ref": t.id.to_string(), "verification_type": h.verification_type, "verification_spec": spec,
            "reference_solution": h.reference_solution, "validation_status": or_null(&t.validation_status),
            "validation_report": t.validation_report_json.0,
        }))
    }).collect();
    json!({
        "format": "palinex-benchmark-v1",
        "benchmark": {
            "name": bench.name, "description": or_null(&bench.description), "version": or(&bench.version, "1"),
            "origin": or(&bench.origin, "imported"), "language": or_null(&bench.language),
        },
        "tasks": tasks, "hidden_tests": tests,
    })
}

// ---- Commit replay ----

pub fn env_status(status: &str) -> &str {
    match status {
        "candidate" | "draft" => "Not checked yet",
        "ready" => "Ready to check",
        "verified" => "Checked",
        "failed" => "Check failed",
        "" => "—",
        other => other,
    }
}

/// Text from a manifest for the form: no hidden repository ids, one line.
pub fn prefill_text(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest
        .to_uppercase()
        .find("[REDACTED_REPO_ID_")
        .filter(|at| rest.is_char_boundary(*at))
    {
        let Some(end) = rest[at..].find(']') else {
            break;
        };
        out.push_str(&rest[..at]);
        out.push_str("repository");
        rest = &rest[at + end + 1..];
    }
    out.push_str(rest);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Name, language and description for the form "From a description".
pub fn prefill(manifest: &Value) -> (String, String, String) {
    let draft = manifest
        .get("benchmark_task_draft")
        .cloned()
        .unwrap_or_default();
    let first = |places: [Option<&Value>; 2]| {
        prefill_text(
            &places
                .into_iter()
                .flatten()
                .map(text_of)
                .find(|t| !t.is_empty())
                .unwrap_or_default(),
        )
    };
    let name = first([manifest.get("name"), draft.get("title")]);
    let language = first([draft.get("language"), manifest.get("language")]);
    let lines = [
        (
            "Objective",
            first([draft.get("objective"), manifest.get("objective")]),
        ),
        ("Language", language.clone()),
        (
            "Verify command",
            first([draft.get("verify_command"), manifest.get("verify_cmd")]),
        ),
        (
            "Base commit",
            first([draft.get("base_commit"), manifest.get("base_commit")]),
        ),
    ];
    let text = lines
        .iter()
        .filter(|l| !l.1.is_empty())
        .map(|(name, value)| format!("{name}: {value}"))
        .collect::<Vec<_>>()
        .join("\n");
    (
        if name.is_empty() {
            "Environment benchmark".into()
        } else {
            name
        },
        language,
        text,
    )
}

/// The same export as `format=jsonl` of the engine: one record in each line.
pub fn as_jsonl(set: &Value) -> String {
    let list = |name: &str| {
        set.get(name)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    let mut lines = vec![json!({ "type": "benchmark", "benchmark": set.get("benchmark") })];
    lines.extend(
        list("tasks")
            .into_iter()
            .map(|t| json!({ "type": "task", "task": t })),
    );
    lines.extend(
        list("hidden_tests")
            .into_iter()
            .map(|h| json!({ "type": "hidden_test", "hidden_test": h })),
    );
    lines.iter().map(|l| format!("{l}\n")).collect()
}

/// Best weighted pass rate first, then best pass rate.
pub fn ranked(models: &[crate::data::Ranked]) -> Vec<&crate::data::Ranked> {
    let mut order: Vec<_> = models.iter().collect();
    order.sort_by(|a, b| {
        let weighted = |m: &crate::data::Ranked| m.weighted_pass_rate.unwrap_or(-1.0);
        weighted(b)
            .total_cmp(&weighted(a))
            .then(b.pass_rate.total_cmp(&a.pass_rate))
    });
    order
}
