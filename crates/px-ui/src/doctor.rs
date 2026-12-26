//! The merged list of problems behind Doctor, the card on Home and the badge
//! in the sidebar.

use std::cell::RefCell;
use std::rc::Rc;

use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::Value;

use crate::api::{ApiError, Query};
use crate::app::App;
use crate::data::Project;
use crate::fmt;
use crate::route::Route;

/// One problem that repeats in the sessions, with what to do about it.
#[derive(Clone, Debug, PartialEq)]
pub struct Problem {
    pub key: String,
    /// Its id for `/api/remediation/{id}/..`. A general finding has none.
    pub recommendation: Option<String>,
    /// It asks for action now. The others are only worth an eye.
    pub urgent: bool,
    pub count: f64,
    /// "Failing checks"
    pub kind: String,
    pub project_id: Option<i64>,
    pub project: String,
    pub title: String,
    pub what: String,
    pub fix: String,
    pub check: String,
    /// How it was measured.
    pub more: String,
    pub evidence: Vec<Evidence>,
    pub action: Option<Action>,
    /// `improved`, `unchanged`, `regressed` or `insufficient_evidence`, and
    /// what was compared, when somebody looked at it again.
    pub followup: Option<(String, String)>,
}

/// Where a problem can be seen.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Evidence {
    Session(String),
    Event(i64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    FileMap,
    AgentsFile,
    CompareModels,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::FileMap => "Create a file map",
            Action::AgentsFile => "Draft AGENTS.md",
            Action::CompareModels => "Compare models",
        }
    }
}

pub struct Found {
    /// The most urgent first. `None` while nothing is known.
    pub problems: Option<Rc<Vec<Problem>>>,
    pub error: Option<ApiError>,
    pub loading: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Fixes {
    recommendations: Vec<Recommendation>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Recommendation {
    recommendation_id: String,
    project_id: Option<i64>,
    state: String,
    category: String,
    problem_description: String,
    observed_impact: String,
    proposed_intervention: String,
    verification_method: String,
    /// Its fields depend on the category.
    baseline_metric: Value,
    evidence_refs: Vec<String>,
    followup_status: Option<String>,
    followup_summary: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Diagnostics {
    diagnostics: Vec<Diagnostic>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Diagnostic {
    category: String,
    severity: String,
    title: String,
    summary: String,
    recommendation: String,
    evidence_refs: Vec<String>,
}

const FIXES: &str = "/api/remediation?limit=100";
const DIAGNOSTICS: &str = "/api/diagnostics";

/// The problems of one project, or of all. This makes a new report when there
/// is newer data, which takes a while and much memory, so only Doctor calls it.
pub fn list(app: &App, project: Option<i64>) -> Found {
    let (fixes, diagnostics) = match project {
        Some(id) => (
            app.query(&format!("{FIXES}&project_id={id}")),
            app.query(&format!("{DIAGNOSTICS}?project_id={id}")),
        ),
        None => (app.query(FIXES), app.query(DIAGNOSTICS)),
    };
    found(app, fixes, diagnostics)
}

/// The problems of the last report. Home makes the first one.
pub fn known(app: &App) -> Found {
    // What Doctor loaded is never older than the stored report.
    let ready = |data| Query {
        data: Some(data),
        error: None,
        loading: false,
    };
    let fixes: Query<Option<Fixes>> = app
        .api
        .peek(FIXES)
        .map_or_else(|| app.query(&format!("{FIXES}&last=1")), ready);
    let ready = |data| Query {
        data: Some(data),
        error: None,
        loading: false,
    };
    let diagnostics: Query<Option<Diagnostics>> = app
        .api
        .peek(DIAGNOSTICS)
        .map_or_else(|| app.query(&format!("{DIAGNOSTICS}?last=1")), ready);
    let missing = fixes.data.as_ref().is_some_and(|d| d.is_none())
        || diagnostics.data.as_ref().is_some_and(|d| d.is_none());
    if missing && app.route == Route::Home {
        list(app, None)
    } else {
        found(app, fixes, diagnostics)
    }
}

/// Problems to fix now, for the badge in the sidebar. Cheap enough for every
/// build. Zero while nothing is known.
pub fn count(app: &App) -> usize {
    known(app)
        .problems
        .map_or(0, |p| p.iter().filter(|p| p.urgent).count())
}

fn found(app: &App, fixes: Query<Option<Fixes>>, diagnostics: Query<Option<Diagnostics>>) -> Found {
    let projects = app.query::<Vec<Project>>("/api/projects");
    let problems = match (&fixes.data, &diagnostics.data, &projects.data) {
        (Some(f), Some(d), Some(p)) if f.is_some() || d.is_some() => Some(merged(f, d, p)),
        _ => None,
    };
    let loading = fixes.loading || diagnostics.loading || projects.loading;
    Found {
        problems,
        error: fixes.error.or(diagnostics.error).or(projects.error),
        loading,
    }
}

type Answers = (Rc<Option<Fixes>>, Rc<Option<Diagnostics>>, Rc<Vec<Project>>);

/// The list of these answers, kept so that a build does not make it again. The
/// badge and Doctor can show two different ones at the same time.
fn merged(
    fixes: &Rc<Option<Fixes>>,
    diagnostics: &Rc<Option<Diagnostics>>,
    projects: &Rc<Vec<Project>>,
) -> Rc<Vec<Problem>> {
    // Only a cache: the same answers always give the same list.
    thread_local! { static MADE: RefCell<Vec<(Answers, Rc<Vec<Problem>>)>> = const { RefCell::new(Vec::new()) }; }
    MADE.with_borrow_mut(|made| {
        let same = |a: &Answers| {
            Rc::ptr_eq(&a.0, fixes) && Rc::ptr_eq(&a.1, diagnostics) && Rc::ptr_eq(&a.2, projects)
        };
        if let Some((_, list)) = made.iter().find(|m| same(&m.0)) {
            return list.clone();
        }
        let empty = (Fixes::default(), Diagnostics::default());
        let (f, d) = (
            Option::as_ref(fixes).unwrap_or(&empty.0),
            Option::as_ref(diagnostics).unwrap_or(&empty.1),
        );
        let list = Rc::new(merge(f, d, projects, Utc::now()));
        if made.len() >= 3 {
            made.remove(0);
        }
        made.push((
            (fixes.clone(), diagnostics.clone(), projects.clone()),
            list.clone(),
        ));
        list
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Reads,
    Checks,
    Setup,
    Output,
    Other,
}

impl Kind {
    fn of(category: &str) -> Kind {
        match category {
            c if c.starts_with("repeated_context_read") => Kind::Reads,
            c if c.starts_with("verification_friction") => Kind::Checks,
            c if c.starts_with("recurring_setup_failure") => Kind::Setup,
            "output_budget" | "output_truncation" => Kind::Output,
            _ => Kind::Other,
        }
    }

    fn label(self, category: &str) -> String {
        match self {
            Kind::Reads => "Files read again and again".into(),
            Kind::Checks => "Failing checks".into(),
            Kind::Setup => "Broken setup steps".into(),
            Kind::Output => "Answers cut off".into(),
            Kind::Other => category.replace('_', " "),
        }
    }

    fn action(self) -> Option<Action> {
        match self {
            Kind::Reads => Some(Action::FileMap),
            Kind::Checks | Kind::Setup => Some(Action::AgentsFile),
            Kind::Output => Some(Action::CompareModels),
            Kind::Other => None,
        }
    }
}

/// Findings about one file or command come first. A general finding of the
/// same kind is added to the first of them, so nothing is listed twice.
fn merge(
    fixes: &Fixes,
    diagnostics: &Diagnostics,
    projects: &[Project],
    now: DateTime<Utc>,
) -> Vec<Problem> {
    let mut problems: Vec<(Kind, String, Problem)> = fixes
        .recommendations
        .iter()
        .map(|r| {
            let kind = Kind::of(&r.category);
            (kind, r.category.clone(), problem(r, kind, projects, now))
        })
        .collect();
    for d in &diagnostics.diagnostics {
        let kind = Kind::of(&d.category);
        let same = problems
            .iter_mut()
            .find(|p| p.0 == kind && (kind != Kind::Other || p.1 == d.category));
        if let Some((_, _, first)) = same {
            first.more += &format!(" Overall: {}", plain(&d.summary, projects));
            continue;
        }
        problems.push((
            kind,
            d.category.clone(),
            Problem {
                key: format!("diag-{}-{}", d.category, d.title),
                recommendation: None,
                urgent: ["critical", "high", "error"].contains(&&*d.severity.to_lowercase()),
                count: 0.0,
                kind: kind.label(&d.category),
                project_id: None,
                project: String::new(),
                title: plain(&d.title, projects),
                what: plain(&d.summary, projects),
                fix: plain(&d.recommendation, projects),
                check: String::new(),
                more: String::new(),
                evidence: evidence(&d.evidence_refs),
                action: kind.action(),
                followup: None,
            },
        ));
    }
    let mut problems: Vec<Problem> = problems.into_iter().map(|p| p.2).collect();
    problems.sort_by(|a, b| b.urgent.cmp(&a.urgent).then(b.count.total_cmp(&a.count)));
    problems
}

fn problem(r: &Recommendation, kind: Kind, projects: &[Project], now: DateTime<Utc>) -> Problem {
    let metric = |name: &str| &r.baseline_metric[name];
    let number = |name: &str| metric(name).as_f64().unwrap_or(0.0);
    let word = |name: &str| metric(name).as_str().filter(|s| !s.is_empty());
    let [mut title, mut what, mut fix, mut check] = [
        &r.problem_description,
        &r.observed_impact,
        &r.proposed_intervention,
        &r.verification_method,
    ]
    .map(|s| plain(s, projects));
    let again = "Work as usual for some sessions, then look here again.";
    if let (Kind::Reads, Some(path)) = (kind, word("path").filter(|_| number("read_count") > 0.0)) {
        let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
        title = format!(
            "{name} was read {} times",
            fmt::number(number("read_count"))
        );
        what = format!(
            "Agents opened {path} in {}. Every read costs tokens again.",
            fmt::count(number("session_count") as i64, "session")
        );
        fix = "Describe this file in a short map of the project, or start new sessions from a handoff. Update the text when the file changes.".into();
        check = format!("{again} The number of reads per session should go down.");
    } else if let (Kind::Checks, Some(command)) = (kind, word("command")) {
        let (failed, passed) = (number("failure_count"), number("success_count"));
        title = format!(
            "{command} failed {} of {}",
            fmt::number(failed),
            fmt::count((failed + passed) as i64, "time")
        );
        what = "Agents run this command to check their work. When it fails for a reason outside the task, they lose time on it.".into();
        fix = format!(
            "Run {command} yourself and repair what stops it. Then write the exact command, and what it needs, into AGENTS.md."
        );
        check = format!("Run {command} again. Then see if the failures stop in new sessions.");
    } else if let (Kind::Setup, Some(error)) = (kind, word("failure_signature")) {
        let sessions = metric("supporting_sessions").as_array().map_or(0, Vec::len);
        title = format!(
            "\"{error}\" came back {}",
            fmt::count(number("occurrence_count") as i64, "time")
        );
        what = format!(
            "Agents hit the same error in {}. Each time they had to find a way around it.",
            fmt::count(sessions as i64, "session")
        );
        // The next command that worked is often unrelated. Offer it only when
        // it helped more than once and can be read at a glance.
        let recipe = metric("recovery_recipe");
        let command = recipe["command"]
            .as_str()
            .filter(|c| !c.is_empty() && c.encode_utf16().count() <= 100);
        fix = match command.filter(|_| recipe["successful_observations"].as_f64() > Some(1.0)) {
            Some(command) => format!("This command worked after the error in more than one session: {command}. Check that it fits, then write it into AGENTS.md."),
            None => "Open a session to see the cause. Then write the setup step that works into AGENTS.md.".into(),
        };
        check = again.into();
    }
    // Old or small problems stay in the list, but do not ask for action.
    let count = ["read_count", "failure_count", "occurrence_count"]
        .map(number)
        .into_iter()
        .find(|n| *n > 0.0)
        .unwrap_or(0.0);
    let recent = word("latest_observation_at")
        .and_then(fmt::date)
        .is_none_or(|seen| (now - seen.with_timezone(&Utc)).num_days() < 30);
    let large = kind != Kind::Reads || number("repeated_read_sessions") >= 5.0;
    Problem {
        key: format!("rec-{}", r.recommendation_id),
        recommendation: Some(r.recommendation_id.clone()),
        urgent: ["actionable", "regressed"].contains(&&*r.state) && recent && large,
        count,
        kind: kind.label(&r.category),
        project_id: r.project_id.filter(|id| *id != 0),
        project: projects
            .iter()
            .find(|p| Some(p.id) == r.project_id)
            .map_or(String::new(), |p| p.name.clone()),
        title,
        what,
        fix,
        check,
        more: plain(&r.observed_impact, projects),
        evidence: evidence(&r.evidence_refs),
        action: kind.action(),
        followup: r.followup_status.clone().map(|status| {
            (
                status,
                plain(r.followup_summary.as_deref().unwrap_or(""), projects),
            )
        }),
    }
}

/// The references that can be opened: `event:12`, `E12` and `session:..`.
fn evidence(refs: &[String]) -> Vec<Evidence> {
    refs.iter()
        .filter_map(|r| match r.strip_prefix("session:") {
            Some(id) => (!id.is_empty()).then(|| Evidence::Session(id.into())),
            None => r
                .strip_prefix("event:")
                .or_else(|| r.strip_prefix('E'))?
                .parse()
                .ok()
                .map(Evidence::Event),
        })
        .collect()
}

/// Text of the engine in plain words. For other lists that show its findings.
pub fn plain_text(app: &App, text: &str) -> String {
    plain(
        text,
        app.query::<Vec<Project>>("/api/projects")
            .data
            .as_deref()
            .map_or(&[], |p| p),
    )
}

/// The words of the engine as a person would write them: "3 file(s)" is
/// "3 files", ">=2" is "at least 2", and "project #1" is its name.
fn plain(text: &str, projects: &[Project]) -> String {
    let named = names(&text.replace('`', ""), projects);
    let mut out = String::with_capacity(named.len());
    let mut rest = named.as_str();
    while let Some(at) = rest.find(['(', '>']) {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        if let Some(after) = rest.strip_prefix(">=") {
            let after = after.trim_start();
            if after.starts_with(|c: char| c.is_ascii_digit()) {
                out.push_str("at least ");
                rest = after;
                continue;
            }
        } else if let Some((after, es)) = rest
            .strip_prefix("(s)")
            .map(|a| (a, false))
            .or_else(|| rest.strip_prefix("(es)").map(|a| (a, true)))
            && plural(&mut out, es)
        {
            rest = after;
            continue;
        }
        out.push_str(&rest[..1]);
        rest = &rest[1..];
    }
    out + rest
}

/// Gives the last word of `out` its ending. The number before it decides.
fn plural(out: &mut String, es: bool) -> bool {
    let start = out.len()
        - out
            .bytes()
            .rev()
            .take_while(u8::is_ascii_alphabetic)
            .count();
    let word = out[start..].to_string();
    if word.is_empty() {
        return false;
    }
    let before = out[..start].strip_suffix(' ').unwrap_or("");
    let digits = before.len() - before.bytes().rev().take_while(u8::is_ascii_digit).count();
    match before[digits..].parse::<i64>() {
        Ok(n) => {
            let ends = |end: &[&str]| end.iter().any(|e| word.to_lowercase().ends_with(e));
            let many = if ends(&["s", "x", "ch", "sh"]) {
                format!("{word}es")
            } else {
                format!("{word}s")
            };
            out.truncate(digits);
            out.push_str(&fmt::count_as(n, &word, &many));
            true
        }
        Err(_) if es => false,
        Err(_) => {
            out.push('s');
            true
        }
    }
}

fn names(text: &str, projects: &[Project]) -> String {
    const MARK: &str = "project #";
    let small = text.to_ascii_lowercase();
    let (mut out, mut from) = (String::with_capacity(text.len()), 0);
    while let Some(at) = small[from..].find(MARK).map(|at| from + at) {
        let id = at + MARK.len();
        let end = id + small[id..].bytes().take_while(u8::is_ascii_digit).count();
        out.push_str(&text[from..at]);
        match projects.iter().find(|p| small[id..end].parse() == Ok(p.id)) {
            Some(project) if !project.name.is_empty() => out.push_str(&project.name),
            _ => out.push_str(&text[at..end]),
        }
        from = end;
    }
    out + &text[from..]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn made(recommendations: Value, diagnostics: Value) -> Vec<Problem> {
        let projects = [
            Project {
                id: 1,
                name: "acme-api".into(),
                ..Project::default()
            },
            Project {
                id: 2,
                name: "py-billing".into(),
                ..Project::default()
            },
        ];
        let fixes: Fixes =
            serde_json::from_value(json!({ "recommendations": recommendations })).unwrap();
        let diagnostics: Diagnostics =
            serde_json::from_value(json!({ "diagnostics": diagnostics })).unwrap();
        merge(
            &fixes,
            &diagnostics,
            &projects,
            "2026-12-25T00:00:00Z".parse().unwrap(),
        )
    }

    fn check(id: &str, failed: i64, seen: &str) -> Value {
        json!({ "recommendation_id": id, "project_id": 2, "state": "actionable", "category": "verification_friction",
            "observed_impact": "Verification command `pytest -q` failed 3 time(s) and succeeded 14 time(s) in project #2.",
            "baseline_metric": { "command": "pytest -q", "failure_count": failed, "success_count": 14, "latest_observation_at": seen },
            "evidence_refs": ["event:899", "file:src/a.py", "session:seed:pi:1", "E7", "E7x"], "followup_status": null })
    }

    #[test]
    fn a_general_finding_joins_the_specific_one() {
        let general = json!([{ "category": "verification_friction", "severity": "high", "title": "Friction", "summary": "Edit errors occurred 20 time(s) across >=3 session(s)." }]);
        let list = made(json!([check("a", 3, "2026-12-19T11:37:19Z")]), general);
        assert_eq!(list.len(), 1);
        let p = &list[0];
        assert_eq!(
            (&*p.title, &*p.project, p.urgent),
            ("pytest -q failed 3 of 17 times", "py-billing", true)
        );
        assert_eq!(
            p.more,
            "Verification command pytest -q failed 3 times and succeeded 14 times in py-billing. \
            Overall: Edit errors occurred 20 times across at least 3 sessions."
        );
        assert_eq!(
            p.evidence,
            [
                Evidence::Event(899),
                Evidence::Session("seed:pi:1".into()),
                Evidence::Event(7)
            ]
        );
        assert_eq!(p.action, Some(Action::AgentsFile));
    }

    #[test]
    fn old_and_small_problems_do_not_ask_for_action() {
        let reads = json!({ "recommendation_id": "r", "state": "actionable", "category": "repeated_context_read",
            "baseline_metric": { "path": "src\\api\\client.rs", "read_count": 1220, "session_count": 1, "repeated_read_sessions": 4 } });
        let list = made(
            json!([
                reads,
                check("old", 9, "2026-11-01T00:00:00Z"),
                check("new", 2, "2026-12-20T00:00:00Z")
            ]),
            json!([]),
        );
        let order: Vec<_> = list.iter().map(|p| (&*p.key, p.urgent)).collect();
        assert_eq!(
            order,
            [("rec-new", true), ("rec-r", false), ("rec-old", false)]
        );
        assert_eq!(list[1].title, "client.rs was read 1,220 times");
        assert_eq!(
            list[1].what,
            "Agents opened src\\api\\client.rs in 1 session. Every read costs tokens again."
        );
    }

    #[test]
    fn a_setup_command_is_offered_only_when_it_helped_twice() {
        let setup = |helped: i64| {
            json!([{ "recommendation_id": "s", "state": "regressed", "category": "recurring_setup_failure",
            "baseline_metric": { "failure_signature": "no module x", "occurrence_count": 4, "supporting_sessions": ["a", "b"],
                "recovery_recipe": { "command": "pip install x", "successful_observations": helped } } }])
        };
        assert!(made(setup(2), json!([]))[0].fix.contains("pip install x"));
        assert!(!made(setup(1), json!([]))[0].fix.contains("pip install x"));
        assert_eq!(
            made(setup(1), json!([]))[0].title,
            "\"no module x\" came back 4 times"
        );
    }

    #[test]
    fn words_of_the_engine_become_plain() {
        let projects = [Project {
            id: 1,
            name: "acme-api".into(),
            ..Project::default()
        }];
        let of = |text: &str| plain(text, &projects);
        assert_eq!(
            of("1 file(s), 2 pass(es), 1200 read(s), item(s) >= 3 in Project #1"),
            "1 file, 2 passes, 1,200 reads, items at least 3 in acme-api"
        );
        assert_eq!(
            of("project #9 (s) é(es) a > b"),
            "project #9 (s) é(es) a > b"
        );
    }
}
