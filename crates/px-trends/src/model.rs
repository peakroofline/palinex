//! Everything the Trends page says, computed from the facts of the server.
//! It runs once for each change of the period, the comparison or a filter.
//! The rules are those of trends.js in the dashboard.

use std::collections::HashMap;

use chrono::{Datelike, Months, NaiveDate};
use px_ui::WorkFilter;
use px_ui::models::grouped;
use serde::Deserialize;

use crate::words::{
    agent_name, change, date, duration, full_day, iso, model_name, month_name, number, percent,
    round, short_day, tenth, tokens, unnamed,
};

pub const DAY: i64 = 86_400;
const HOUR: i64 = 3600;

/// A name of an agent, model or project, as its place in `Facts::names`.
pub type Id = u32;
pub const CLOSED: Id = 0;
pub const OPEN: Id = 1;
pub const UNKNOWN: Id = 2;
/// Everything without a series of its own.
pub const OTHER: Id = 3;

// ---- facts ----

#[derive(Deserialize, Default)]
#[serde(default)]
struct Raw {
    now: i64,
    daily: Vec<(i64, String, String, f64)>,
    hourly: Vec<(i64, String, String, f64)>,
    requests: Vec<(i64, String, String, f64, f64, f64)>,
    work: Vec<(i64, f64)>,
    commits: Vec<(i64, String, Option<String>, Option<String>)>,
    edits: Vec<(i64, String, String, f64)>,
    models: HashMap<String, String>,
    missing_folders: i64,
}

#[derive(Clone, Copy)]
pub struct Row {
    at: i64,
    agent: Id,
    model: Id,
    size: f64,
}
#[derive(Clone, Copy)]
pub struct Request {
    at: i64,
    agent: Id,
    model: Id,
    secs: f64,
    tools: f64,
    failed: f64,
}
#[derive(Clone, Copy)]
struct Commit {
    at: i64,
    project: Id,
    agent: Option<Id>,
    model: Option<Id>,
}
#[derive(Clone, Copy)]
struct Edit {
    day: i64,
    kind: Id,
    agent: Id,
    count: f64,
}

#[derive(Deserialize)]
#[serde(from = "Raw")]
pub struct Facts {
    now: i64,
    names: Vec<String>,
    /// Closed, open or unknown, for each name.
    weight: Vec<Id>,
    unnamed: Vec<bool>,
    /// `at` is in seconds.
    daily: Vec<Row>,
    hourly: Vec<Row>,
    requests: Vec<Request>,
    /// Start of the hour and seconds of work.
    work: Vec<(i64, f64)>,
    commits: Vec<Commit>,
    edits: Vec<Edit>,
    missing_folders: i64,
}

impl From<Raw> for Facts {
    fn from(raw: Raw) -> Self {
        let mut names: Vec<String> = ["closed", "open", "unknown", "\0other"]
            .map(String::from)
            .to_vec();
        let mut found = HashMap::new();
        let mut id = |name: String| {
            *found.entry(name).or_insert_with_key(|name| {
                names.push(name.clone());
                names.len() as Id - 1
            })
        };
        let mut rows = |list: Vec<(i64, String, String, f64)>, step: i64| -> Vec<Row> {
            list.into_iter()
                .map(|(at, agent, model, size)| Row {
                    at: at * step,
                    agent: id(agent),
                    model: id(model),
                    size,
                })
                .collect()
        };
        let (daily, hourly) = (rows(raw.daily, DAY), rows(raw.hourly, HOUR));
        let requests = raw
            .requests
            .into_iter()
            .map(|(at, agent, model, secs, tools, failed)| Request {
                at,
                agent: id(agent),
                model: id(model),
                secs,
                tools,
                failed,
            })
            .collect();
        let commits = raw
            .commits
            .into_iter()
            .map(|(at, project, agent, model)| Commit {
                at,
                project: id(project),
                agent: agent.map(&mut id),
                model: model.map(&mut id),
            })
            .collect();
        let edits = raw
            .edits
            .into_iter()
            .map(|(day, kind, agent, count)| Edit {
                day,
                kind: id(kind),
                agent: id(agent),
                count,
            })
            .collect();
        let weight = names
            .iter()
            .map(|n| match raw.models.get(n).map(String::as_str) {
                Some("closed") => CLOSED,
                Some("open") => OPEN,
                _ => UNKNOWN,
            })
            .collect();
        let unnamed = names.iter().map(|n| unnamed(n)).collect();
        Self {
            now: raw.now,
            weight,
            unnamed,
            daily,
            hourly,
            requests,
            commits,
            edits,
            names,
            work: raw
                .work
                .into_iter()
                .map(|(at, secs)| (at * HOUR, secs))
                .collect(),
            missing_folders: raw.missing_folders,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Group {
    #[default]
    Agent,
    Model,
    Weights,
}

impl Facts {
    pub fn is_empty(&self) -> bool {
        self.daily.is_empty() && self.requests.is_empty() && self.commits.is_empty()
    }
    pub fn name(&self, id: Id) -> &str {
        &self.names[id as usize]
    }
    pub fn weight(&self, model: Id) -> Id {
        self.weight[model as usize]
    }
    fn known(&self, id: Id) -> bool {
        !self.unnamed[id as usize]
    }

    pub fn label(&self, group: Group, id: Id) -> String {
        match (group, id) {
            (Group::Weights, CLOSED) => "Closed".into(),
            (Group::Weights, OPEN) => "Open".into(),
            (Group::Weights, _) => "Not known".into(),
            (_, OTHER) => "Other models".into(),
            (Group::Agent, id) => agent_name(self.name(id)),
            (Group::Model, id) => model_name(self.name(id)),
        }
    }

    fn key(&self, group: Group, agent: Id, model: Id) -> Id {
        match group {
            Group::Agent => agent,
            Group::Model => model,
            Group::Weights => self.weight(model),
        }
    }
    fn of_row(&self, group: Group, row: &Row) -> Id {
        self.key(group, row.agent, row.model)
    }
    fn request_in(&self, r: &Request, f: Option<Focus>) -> bool {
        f.is_none_or(|f| self.key(f.group, r.agent, r.model) == f.id)
    }
    fn commit_in(&self, c: &Commit, f: Option<Focus>) -> bool {
        f.is_none_or(|f| match f.group {
            Group::Agent => c.agent == Some(f.id),
            Group::Model => c.model == Some(f.id),
            Group::Weights => c.model.is_some_and(|m| self.weight(m) == f.id),
        })
    }
}

// ---- sums ----

/// Sums by name, in the order in which the names came.
#[derive(Clone, Default)]
struct Totals {
    list: Vec<(Id, f64)>,
    place: HashMap<Id, usize>,
}

impl Totals {
    fn of(items: impl Iterator<Item = (Id, f64)>) -> Self {
        let mut t = Self::default();
        for (id, v) in items {
            t.add(id, v);
        }
        t
    }
    fn add(&mut self, id: Id, v: f64) {
        let next = self.list.len();
        let place = *self.place.entry(id).or_insert(next);
        if place == next {
            self.list.push((id, v));
        } else {
            self.list[place].1 += v;
        }
    }
    fn get(&self, id: Id) -> f64 {
        self.place.get(&id).map_or(0.0, |i| self.list[*i].1)
    }
    fn sum(&self) -> f64 {
        self.list.iter().map(|e| e.1).sum()
    }
    /// The largest first.
    fn ranked(&self) -> Vec<(Id, f64)> {
        self.ranked_if(|_| true)
    }
    fn ranked_if(&self, keep: impl Fn(Id) -> bool) -> Vec<(Id, f64)> {
        let mut list: Vec<_> = self.list.iter().copied().filter(|e| keep(e.0)).collect();
        list.sort_by(|a, b| b.1.total_cmp(&a.1));
        list
    }
}

/// The value that this share of the list does not exceed.
fn percentile(mut list: Vec<f64>, share: f64) -> f64 {
    if list.is_empty() {
        return 0.0;
    }
    list.sort_by(f64::total_cmp);
    list[(share * (list.len() - 1) as f64) as usize]
}

fn part(v: f64, all: f64) -> f64 {
    if all > 0.0 { v / all } else { 0.0 }
}

// ---- input ----

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Measured {
    #[default]
    Tokens,
    Requests,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Of {
    #[default]
    All,
    Closed,
    Open,
}

/// What the user chose on the page.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Choice {
    /// The comparison: a key of `PRESETS`, a month or a day.
    pub vs: String,
    pub by: Group,
    pub of: Of,
    pub measure: Measured,
    /// Only this agent, model or kind of model.
    pub show: Option<(Group, String)>,
}

impl Default for Choice {
    fn default() -> Self {
        Self {
            vs: VS.into(),
            by: Group::Agent,
            of: Of::All,
            measure: Measured::Tokens,
            show: None,
        }
    }
}

const VS: &str = "6m";
/// Key, name, and how many days ago the other period ends.
pub const PRESETS: [(&str, &str, i64); 5] = [
    ("prev", "The period before", 0),
    ("3m", "3 months ago", 91),
    ("6m", "6 months ago", 182),
    ("1y", "1 year ago", 365),
    ("off", "No comparison", 0),
];

/// The first day of `2026-12`.
fn month_of(text: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(
        &format!("{}-01", text.get(..7).filter(|t| *t == text)?),
        "%Y-%m-%d",
    )
    .ok()
}
fn day_of(text: &str) -> Option<i64> {
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        .map(number_of)
}
fn number_of(d: NaiveDate) -> i64 {
    d.and_time(chrono::NaiveTime::MIN).and_utc().timestamp() / DAY
}

/// A saved comparison, when it makes sense.
pub fn valid_vs(vs: &str) -> &str {
    if PRESETS.iter().any(|p| p.0 == vs) || month_of(vs).is_some() || day_of(vs).is_some() {
        vs
    } else {
        VS
    }
}

/// The period at the top of the page: its key and own dates.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Range {
    pub kind: String,
    pub custom: Option<(String, String)>,
}

impl Range {
    /// First and last day. `None`: no limit.
    fn days(&self, today: i64) -> (Option<i64>, Option<i64>) {
        let d = date(today);
        let since = |days: i64| (Some(today - days), Some(today));
        match &*self.kind {
            "today" => since(0),
            "yesterday" => (Some(today - 1), Some(today - 1)),
            "24h" => since(1),
            "7d" => since(6),
            "30d" => since(29),
            "90d" => since(89),
            "180d" => since(179),
            "365d" | "1y" => since(364),
            "this_month" => since(i64::from(d.day0())),
            "previous_month" => {
                let end = today - i64::from(d.day0()) - 1;
                (Some(end - i64::from(date(end).day0())), Some(end))
            }
            "this_year" => since(i64::from(d.ordinal0())),
            "custom" => {
                let (from, to) = self
                    .custom
                    .as_ref()
                    .map_or((None, None), |(a, b)| (day_of(a), day_of(b)));
                if from.zip(to).is_some_and(|(a, b)| a > b) {
                    (to, from)
                } else {
                    (from, to)
                }
            }
            _ => (None, None),
        }
    }
}

// ---- periods ----

/// From `t0` until before `t1`, in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Period {
    pub t0: i64,
    pub t1: i64,
    pub hourly: bool,
}

impl Period {
    /// Both days included.
    fn days(from: i64, to: i64) -> Self {
        Self {
            t0: from * DAY,
            t1: (to + 1) * DAY,
            hourly: false,
        }
    }
    fn has(&self, at: i64) -> bool {
        at >= self.t0 && at < self.t1
    }
    fn work(&self, facts: &Facts, agent: Option<Id>, model: Option<Id>) -> WorkFilter {
        let name = |id: Option<Id>| id.map(|id| facts.name(id).to_string());
        let day = |at: i64| (!self.hourly).then(|| iso(at.div_euclid(DAY)));
        WorkFilter {
            agent: name(agent),
            model: name(model),
            from: day(self.t0),
            to: day(self.t1 - DAY),
            ..Default::default()
        }
    }
}

pub struct Periods {
    pub now: Period,
    /// What the comparison calls "now". Long periods compare their last 30
    /// days, because "now" is not a year.
    pub current: Period,
    pub then: Option<Period>,
    pub name: String,
    pub first: i64,
    pub today: i64,
    /// Days that a day in the calendar picks.
    pub length: i64,
}

pub fn periods(facts: &Facts, range: &Range, vs: &str) -> Periods {
    let today = facts.now.div_euclid(DAY);
    let first = facts
        .daily
        .iter()
        .map(|r| r.at / DAY)
        .min()
        .unwrap_or(today)
        .min(today);
    let hourly = range.kind == "24h";
    let hour = (facts.now.div_euclid(HOUR) + 1) * HOUR;
    let (from, to) = range.days(today);
    let to = to.unwrap_or(today).min(today);
    let from = from.unwrap_or(first).min(to);
    let now = if hourly {
        Period {
            t0: hour - DAY,
            t1: hour,
            hourly,
        }
    } else {
        Period::days(from, to)
    };
    let days = if hourly { 1 } else { to - from + 1 };
    let long = days > 92;
    let current = if long { Period::days(to - 29, to) } else { now };
    // One day of months ago says little, so short periods meet 30 days.
    let length = if days < 28 || long { 30 } else { days };
    let ends = |day: i64| Period::days(day - length + 1, day);
    let (then, name) = if vs == "prev" {
        let step = current.t1 - current.t0;
        (
            Some(Period {
                t0: current.t0 - step,
                t1: current.t0,
                hourly,
            }),
            "the period before".into(),
        )
    } else if let Some(p) = PRESETS.iter().find(|p| p.0 == vs) {
        (
            (p.2 > 0).then(|| ends(to - p.2)),
            if p.2 > 0 { p.1.into() } else { String::new() },
        )
    } else if let Some(start) = month_of(vs) {
        let (a, b) = (number_of(start), number_of(start + Months::new(1)));
        (Some(Period::days(a, b - 1)), month_name(a))
    } else if let Some(day) = day_of(vs) {
        (
            Some(ends(day)),
            format!("{} to {}", short_day(day - length + 1), full_day(day)),
        )
    } else {
        (None, String::new())
    };
    Periods {
        now,
        current,
        then,
        name,
        first,
        today,
        length,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub t0: i64,
    pub t1: i64,
    pub name: String,
    pub week: bool,
}

/// Steps of the charts: hours, days, weeks or months. They follow each other.
/// `clock` writes the time of an hour.
pub fn steps(p: Period, clock: fn(i64) -> String) -> Vec<Step> {
    let days = round((p.t1 - p.t0) as f64 / DAY as f64) as i64;
    let every = |from: i64, size: i64| {
        (0..)
            .map(move |i| from + i * size)
            .take_while(move |t| *t < p.t1)
    };
    if p.hourly {
        every(p.t0, HOUR)
            .map(|t| Step {
                t0: t,
                t1: t + HOUR,
                name: clock(t),
                week: false,
            })
            .collect()
    } else if days <= 31 {
        every(p.t0, DAY)
            .map(|t| Step {
                t0: t,
                t1: t + DAY,
                name: short_day(t / DAY),
                week: false,
            })
            .collect()
    } else if days <= 92 {
        let week = 7 * DAY;
        every(p.t1 - (days + 6) / 7 * week, week)
            .map(|t| Step {
                t0: t.max(p.t0),
                t1: t + week,
                name: short_day(t.max(p.t0) / DAY),
                week: true,
            })
            .collect()
    } else {
        let first = date(p.t0 / DAY).with_day(1).unwrap_or_default();
        (0..)
            .map(|m| [m, m + 1].map(|m| number_of(first + Months::new(m)) * DAY))
            .take_while(|t| t[0] < p.t1)
            .map(|[t0, t1]| Step {
                t0,
                t1,
                name: month_name(t0 / DAY),
                week: false,
            })
            .collect()
    }
}

/// The step with this time.
fn step_at(steps: &[Step], at: i64) -> Option<usize> {
    let i = steps.partition_point(|s| s.t1 <= at);
    steps.get(i).filter(|s| at >= s.t0).map(|_| i)
}

// ---- one period ----

pub struct Measure {
    period: Period,
    days: f64,
    /// Tokens or requests, as the page counts.
    rows: Vec<Row>,
    requests: Vec<Request>,
    commits: Vec<Commit>,
    edits: Vec<Edit>,
    size: f64,
    tokens: f64,
    work: f64,
    agent: Totals,
    model: Totals,
    weights: Totals,
    projects: Totals,
}

pub fn measure(facts: &Facts, p: Period, unit: Measured) -> Measure {
    let requests: Vec<Request> = facts
        .requests
        .iter()
        .copied()
        .filter(|r| p.has(r.at))
        .collect();
    let used: Vec<Row> = if p.hourly {
        &facts.hourly
    } else {
        &facts.daily
    }
    .iter()
    .copied()
    .filter(|r| p.has(r.at))
    .collect();
    let tokens = used.iter().map(|r| r.size).sum();
    let rows = match unit {
        Measured::Tokens => used,
        Measured::Requests => requests
            .iter()
            .map(|r| Row {
                at: r.at,
                agent: r.agent,
                model: r.model,
                size: 1.0,
            })
            .collect(),
    };
    let commits: Vec<Commit> = facts
        .commits
        .iter()
        .copied()
        .filter(|c| p.has(c.at))
        .collect();
    let totals = |group| Totals::of(rows.iter().map(|r| (facts.of_row(group, r), r.size)));
    Measure {
        period: p,
        days: round((p.t1 - p.t0) as f64 / DAY as f64).max(1.0),
        size: rows.iter().map(|r| r.size).sum(),
        tokens,
        work: facts.work.iter().filter(|w| p.has(w.0)).map(|w| w.1).sum(),
        agent: totals(Group::Agent),
        model: totals(Group::Model),
        weights: totals(Group::Weights),
        projects: Totals::of(commits.iter().map(|c| (c.project, 1.0))),
        // Edits are stored per day.
        edits: facts
            .edits
            .iter()
            .copied()
            .filter(|e| e.day >= p.t0.div_euclid(DAY) && e.day * DAY < p.t1)
            .collect(),
        rows,
        requests,
        commits,
    }
}

impl Measure {
    fn by(&self, group: Group) -> &Totals {
        match group {
            Group::Agent => &self.agent,
            Group::Model => &self.model,
            Group::Weights => &self.weights,
        }
    }
    fn agents_of(&self, model: Id) -> Vec<Id> {
        Totals::of(
            self.rows
                .iter()
                .filter(|r| r.model == model)
                .map(|r| (r.agent, r.size)),
        )
        .ranked()
        .into_iter()
        .map(|e| e.0)
        .collect()
    }
}

// ---- the page ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Focus {
    pub group: Group,
    pub id: Id,
}

/// A part of the sentence at the top.
#[derive(Debug, PartialEq)]
pub enum Piece {
    Text(String),
    Name(Group, Id, String),
}

pub struct Card {
    pub group: Group,
    pub id: Id,
    pub name: String,
    pub note: String,
    pub bars: Vec<f32>,
}
pub struct FocusBar {
    pub focus: Focus,
    pub name: String,
    pub parts: Vec<String>,
    pub used: String,
    pub work: WorkFilter,
}

pub struct Run {
    pub model: Option<Id>,
    pub name: String,
    pub short: String,
    pub when: String,
    pub months: usize,
}
pub struct Month {
    pub name: String,
    pub top: Vec<(Id, String, String)>,
}
pub struct Eras {
    pub runs: Vec<Run>,
    pub months: Vec<Month>,
}

/// One chart of the usage part.
pub struct Strip {
    pub value: String,
    pub note: String,
    pub bars: Vec<f32>,
}
pub struct Usage {
    pub group: Group,
    pub labels: Vec<String>,
    pub heads: Vec<String>,
    /// The first at the bottom. `OTHER` is the rest.
    pub series: Vec<(Id, String, Vec<f32>)>,
    /// Without its bars: they are `series`.
    pub size: Strip,
    pub work: Option<Strip>,
    pub commits: Strip,
    pub long: Strip,
    /// When, amount, time with an agent, commits.
    pub table: Vec<[String; 4]>,
}

pub struct Who {
    pub id: Id,
    pub name: String,
    pub share: String,
}
pub struct Side {
    pub title: String,
    pub when: String,
    pub mix: Vec<(Id, String, f32)>,
    pub agents: Vec<Who>,
    pub models: Vec<Who>,
    pub open: String,
    pub shipped: Vec<(String, String)>,
}
/// `bars` are shares of the larger one: then, now.
pub struct Line {
    pub text: String,
    pub then: String,
    pub now: String,
    pub bars: [f32; 2],
    pub change: String,
}
pub enum Compared {
    Off,
    /// Almost nothing was recorded then.
    Thin(String),
    Full {
        note: &'static str,
        sides: Box<[Side; 2]>,
        lines: Vec<Line>,
        new: Vec<(Id, String)>,
        gone: Vec<(Id, String)>,
    },
}

pub struct Node {
    pub id: Id,
    pub name: String,
    pub share: String,
    pub y: f32,
    pub h: f32,
    pub work: Option<WorkFilter>,
}
/// From a model at `left` (top and height) to an agent at `right`.
pub struct Ribbon {
    pub agent: Id,
    pub left: [f32; 2],
    pub right: [f32; 2],
    pub dim: bool,
    pub title: String,
    pub amount: String,
    pub share: String,
}
pub struct Flow {
    pub height: f32,
    pub models: Vec<Node>,
    pub agents: Vec<Node>,
    pub ribbons: Vec<Ribbon>,
}

pub struct Share {
    pub name: String,
    pub value: String,
    pub part: f32,
}
pub struct Output {
    pub shipped: Vec<Share>,
    pub linked: Option<String>,
    pub changed: Vec<Share>,
}

pub struct ModelRow {
    pub agent: Id,
    pub model: Id,
    pub agent_name: String,
    pub name: String,
    pub requests: String,
    pub time: String,
    /// Shares of the longest one.
    pub typical: f32,
    pub long: f32,
    pub calls: String,
    pub failed: String,
    pub of_agent: WorkFilter,
    pub work: WorkFilter,
}

pub struct Page {
    pub periods: Periods,
    pub unit: &'static str,
    pub focus: Option<Focus>,
    pub lead: Vec<Piece>,
    /// Top agent, closed model and open model.
    pub cards: [Option<Card>; 3],
    pub cards_foot: &'static str,
    pub bar: Option<FocusBar>,
    pub eras: Option<Eras>,
    pub usage: Usage,
    pub compared: Compared,
    /// `None`: no models of this kind.
    pub flow: Option<Flow>,
    pub output: Output,
    pub models: Vec<ModelRow>,
    /// Requests that a model needs to show.
    pub need: usize,
    pub missing_folders: i64,
    /// The main agents, for the light behind the cards.
    pub glow: Vec<Id>,
}

struct Maker<'a> {
    facts: &'a Facts,
    choice: &'a Choice,
    focus: Option<Focus>,
    clock: fn(i64) -> String,
}

pub fn page(facts: &Facts, range: &Range, choice: &Choice, clock: fn(i64) -> String) -> Page {
    let p = periods(facts, range, valid_vs(&choice.vs));
    let focus = choice.show.as_ref().and_then(|(group, name)| {
        let id = facts
            .names
            .iter()
            .skip(if *group == Group::Weights { 0 } else { 4 })
            .position(|n| n == name)? as Id;
        let id = if *group == Group::Weights { id } else { id + 4 };
        let used =
            *group == Group::Weights || facts.daily.iter().any(|r| facts.of_row(*group, r) == id);
        used.then_some(Focus { group: *group, id })
    });
    let m = Maker {
        facts,
        choice,
        focus,
        clock,
    };
    let now = measure(facts, p.now, choice.measure);
    let current = measure(facts, p.current, choice.measure);
    let then = p.then.map(|then| measure(facts, then, choice.measure));
    let thin = then
        .as_ref()
        .is_some_and(|t| t.tokens < 1e5 || t.requests.len() < 5);
    let solid = then.as_ref().filter(|_| !thin);
    let (models, need) = m.models(&now);
    Page {
        unit: m.unit(),
        focus,
        lead: m.lead(&now, &current, solid, &p.name, range.kind == "all"),
        cards: m.cards(&now, solid),
        cards_foot: if now.period.hourly {
            "by hour"
        } else {
            "last 12 months"
        },
        bar: m.bar(&now),
        eras: m.eras(&now),
        usage: m.usage(&now, &current, solid, &p.name),
        compared: match then {
            None => Compared::Off,
            Some(_) if thin => Compared::Thin(p.name.clone()),
            Some(then) => m.compared(&current, &then, &p.name),
        },
        flow: m.flow(&now),
        output: m.output(&now),
        models,
        need,
        missing_folders: facts.missing_folders,
        glow: now.agent.ranked().iter().take(2).map(|e| e.0).collect(),
        periods: p,
    }
}

fn first_up(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map_or_else(String::new, |f| f.to_uppercase().chain(c).collect())
}

impl Maker<'_> {
    fn unit(&self) -> &'static str {
        match self.choice.measure {
            Measured::Tokens => "tokens",
            Measured::Requests => "requests",
        }
    }
    fn amount(&self, v: f64) -> String {
        match self.choice.measure {
            Measured::Tokens => tokens(v),
            Measured::Requests => number(v),
        }
    }

    fn lead(
        &self,
        now: &Measure,
        current: &Measure,
        then: Option<&Measure>,
        name: &str,
        all: bool,
    ) -> Vec<Piece> {
        let text = |s: String| Piece::Text(s);
        let Some(&(main, _)) = now.model.ranked_if(|m| self.facts.known(m)).first() else {
            return vec![text("Nothing was recorded in this period.".into())];
        };
        let pace = then
            .filter(|t| t.size > 0.0)
            .map_or(0.0, |t| current.size / current.days / (t.size / t.days));
        let unit = self.unit();
        let words = match pace {
            0.0 => None,
            p if p >= 1.05 => Some(format!(
                "{} times as many {unit} a day as {name}.",
                number(tenth(p))
            )),
            p if p <= 0.95 => Some(format!(
                "{} fewer {unit} a day than {name}.",
                percent(1.0 - p)
            )),
            _ => None,
        };
        if all {
            let since = format!(
                "Since {}: {} tokens, {} hours with agents and {} commits.",
                month_name(now.period.t0 / DAY),
                tokens(now.tokens),
                number(now.work / 3600.0),
                number(now.commits.len() as f64)
            );
            return vec![text(
                since + &words.map_or(String::new(), |w| format!(" You now use {w}")),
            )];
        }
        let name = |group, id| Piece::Name(group, id, self.facts.label(group, id));
        let agent = now.agents_of(main)[0];
        vec![
            text("You mostly use ".into()),
            name(Group::Model, main),
            text(" in ".into()),
            name(Group::Agent, agent),
            text(format!(
                ".{}",
                words.map_or(String::new(), |w| format!(" That is {w}"))
            )),
        ]
    }

    fn cards(&self, now: &Measure, then: Option<&Measure>) -> [Option<Card>; 3] {
        let facts = self.facts;
        let year;
        let history = if now.period.hourly {
            now
        } else {
            year = measure(
                facts,
                Period {
                    t0: now.period.t1 - 360 * DAY,
                    t1: now.period.t1,
                    hourly: false,
                },
                self.choice.measure,
            );
            &year
        };
        let at = steps(history.period, self.clock);
        let model = |weight| {
            now.model
                .ranked_if(|m| facts.weight(m) == weight && facts.known(m))
                .first()
                .copied()
        };
        let card = |group: Group, entry: Option<(Id, f64)>| {
            let (id, size) = entry?;
            let mut bars = vec![0.0; at.len()];
            for r in history.rows.iter().filter(|r| facts.of_row(group, r) == id) {
                if let Some(i) = step_at(&at, r.at) {
                    bars[i] += r.size as f32;
                }
            }
            let mut notes = vec![format!(
                "{} of {}",
                percent(part(size, now.size)),
                self.unit()
            )];
            notes.push(if group == Group::Agent {
                let count = Totals::of(
                    now.rows
                        .iter()
                        .filter(|r| r.agent == id)
                        .map(|r| (r.model, 1.0)),
                )
                .list
                .len();
                format!("{count} {}", if count == 1 { "model" } else { "models" })
            } else {
                let agents: Vec<String> = now
                    .agents_of(id)
                    .into_iter()
                    .take(2)
                    .map(|a| facts.label(Group::Agent, a))
                    .collect();
                format!("in {}", agents.join(" and "))
            });
            if let Some(then) = then {
                let before = part(then.by(group).get(id), then.size);
                notes.push(if before > 0.0 {
                    format!("was {}", percent(before))
                } else {
                    "new since then".into()
                });
            }
            Some(Card {
                group,
                id,
                name: facts.label(group, id),
                note: notes.join(" · "),
                bars,
            })
        };
        [
            card(Group::Agent, now.agent.ranked().first().copied()),
            card(Group::Model, model(CLOSED)),
            card(Group::Model, model(OPEN)),
        ]
    }

    fn bar(&self, now: &Measure) -> Option<FocusBar> {
        let (facts, focus) = (self.facts, self.focus?);
        let requests: Vec<f64> = now
            .requests
            .iter()
            .filter(|r| facts.request_in(r, Some(focus)))
            .map(|r| r.secs)
            .collect();
        let days = || {
            facts
                .daily
                .iter()
                .filter(|r| facts.of_row(focus.group, r) == focus.id)
                .map(|r| r.at / DAY)
        };
        let mut parts = vec![format!(
            "{} {}",
            self.amount(now.by(focus.group).get(focus.id)),
            self.unit()
        )];
        if self.choice.measure == Measured::Tokens {
            parts.push(format!("{} requests", number(requests.len() as f64)));
        }
        parts.push(format!(
            "{} commits linked",
            number(
                now.commits
                    .iter()
                    .filter(|c| facts.commit_in(c, Some(focus)))
                    .count() as f64
            )
        ));
        if !requests.is_empty() {
            parts.push(format!(
                "typical run {}",
                duration(percentile(requests, 0.5))
            ));
        }
        let used = days()
            .min()
            .zip(days().max())
            .map_or(String::new(), |(a, b)| {
                format!("first used {}, last used {}", full_day(a), full_day(b))
            });
        let only = |group| (focus.group == group).then_some(focus.id);
        Some(FocusBar {
            focus,
            name: facts.label(focus.group, focus.id),
            parts,
            used,
            work: now
                .period
                .work(facts, only(Group::Agent), only(Group::Model)),
        })
    }

    /// The main model of each month, and the two behind it.
    fn eras(&self, now: &Measure) -> Option<Eras> {
        if now.days <= 92.0 {
            return None;
        }
        let at = steps(now.period, self.clock);
        let mut sizes = vec![Totals::default(); at.len()];
        for r in now.rows.iter().filter(|r| self.facts.known(r.model)) {
            if let Some(i) = step_at(&at, r.at) {
                sizes[i].add(r.model, r.size);
            }
        }
        let enough = match self.choice.measure {
            Measured::Tokens => 1e6,
            Measured::Requests => 5.0,
        };
        let months: Vec<Month> = at
            .iter()
            .zip(&sizes)
            .map(|(s, size)| {
                let all = size.sum();
                let top = size
                    .ranked()
                    .into_iter()
                    .map(|(id, v)| (id, part(v, all)))
                    .filter(|e| all >= enough && e.1 >= 0.03)
                    .take(3)
                    .map(|(id, v)| (id, self.facts.label(Group::Model, id), percent(v)))
                    .collect();
                Month {
                    name: s.name.clone(),
                    top,
                }
            })
            .collect();
        let mut runs: Vec<Run> = Vec::new();
        for (model, list) in months
            .chunk_by(|a, b| a.top.first().map(|t| t.0) == b.top.first().map(|t| t.0))
            .map(|l| (l[0].top.first(), l))
        {
            let when = if list.len() > 1 {
                format!("{} to {}", list[0].name, list[list.len() - 1].name)
            } else {
                list[0].name.clone()
            };
            let name = model.map_or(String::new(), |m| m.1.clone());
            let short = ["Claude ", "Gemini ", "DeepSeek "]
                .iter()
                .find_map(|maker| name.strip_prefix(maker))
                .unwrap_or(&name)
                .to_string();
            runs.push(Run {
                model: model.map(|m| m.0),
                name,
                short,
                when,
                months: list.len(),
            });
        }
        Some(Eras { runs, months })
    }

    fn usage(&self, now: &Measure, current: &Measure, then: Option<&Measure>, name: &str) -> Usage {
        let (facts, f) = (self.facts, self.focus);
        let group = f.map_or(self.choice.by, |f| f.group);
        let at = steps(now.period, self.clock);
        let top: Vec<Id> = now
            .by(group)
            .ranked()
            .into_iter()
            .take(if group == Group::Model { 8 } else { 7 })
            .map(|e| e.0)
            .collect();
        let keep: Vec<Id> = match f {
            Some(f) => vec![f.id],
            None if group == Group::Model => {
                grouped(top.iter().map(|id| facts.name(*id).to_string()).collect())
                    .iter()
                    .filter_map(|n| top.iter().copied().find(|id| facts.name(*id) == n))
                    .collect()
            }
            None => top,
        };
        let mut stacks = vec![vec![0f64; at.len()]; keep.len() + 1];
        for r in &now.rows {
            let id = facts.of_row(group, r);
            let series = keep.iter().position(|k| *k == id).unwrap_or(keep.len());
            if let Some(i) = step_at(&at, r.at) {
                stacks[series][i] += r.size;
            }
        }
        let mut work = vec![0f64; at.len()];
        for w in facts.work.iter().filter(|w| now.period.has(w.0)) {
            if let Some(i) = step_at(&at, w.0) {
                work[i] += w.1;
            }
        }
        let mut commits = vec![0f64; at.len()];
        for i in now
            .commits
            .iter()
            .filter(|c| facts.commit_in(c, f))
            .filter_map(|c| step_at(&at, c.at))
        {
            commits[i] += 1.0;
        }
        let mut runs = vec![Vec::new(); at.len()];
        let mut secs = Vec::new();
        for r in now.requests.iter().filter(|r| facts.request_in(r, f)) {
            secs.push(r.secs);
            if let Some(i) = step_at(&at, r.at) {
                runs[i].push(r.secs);
            }
        }
        // One long run among a few says nothing.
        let long: Vec<f64> = runs
            .into_iter()
            .map(|l| {
                if l.len() >= 10 {
                    percentile(l, 0.9)
                } else {
                    0.0
                }
            })
            .collect();
        let against =
            |value: fn(&Measure) -> f64| match then.filter(|t| f.is_none() && value(t) > 0.0) {
                Some(then) => format!(
                    "{} a day vs {name}",
                    change(value(current) / current.days / (value(then) / then.days))
                ),
                None => String::new(),
            };
        let small = |v: &[f64]| v.iter().map(|v| *v as f32).collect::<Vec<f32>>();
        let table = at
            .iter()
            .enumerate()
            .map(|(i, s)| {
                [
                    s.name.clone(),
                    self.amount(stacks.iter().map(|v| v[i]).sum()),
                    duration(work[i]),
                    number(commits[i]),
                ]
            })
            .collect();
        let short = |name: &str| match name.rsplit_once(" 20") {
            Some((month, year)) if year.len() == 2 => format!("{month} ’{year}"),
            _ => name.into(),
        };
        Usage {
            group,
            labels: at.iter().map(|s| short(&s.name)).collect(),
            heads: at
                .iter()
                .map(|s| {
                    if s.week {
                        format!("Week of {}", s.name)
                    } else {
                        s.name.clone()
                    }
                })
                .collect(),
            series: keep
                .iter()
                .map(|id| (*id, facts.label(group, *id)))
                .chain([(OTHER, "Everything else".into())])
                .zip(&stacks)
                .filter(|((id, _), v)| *id != OTHER || v.iter().any(|v| *v > 0.0))
                .map(|((id, name), v)| (id, name, small(v)))
                .collect(),
            size: Strip {
                value: self.amount(f.map_or(now.size, |f| now.by(f.group).get(f.id))),
                note: against(|m| m.size),
                bars: Vec::new(),
            },
            work: f.is_none().then(|| Strip {
                value: number(tenth(now.work / 3600.0)) + " h",
                note: against(|m| m.work),
                bars: small(&work),
            }),
            commits: Strip {
                value: number(now.commits.iter().filter(|c| facts.commit_in(c, f)).count() as f64),
                note: against(|m| m.commits.len() as f64),
                bars: small(&commits),
            },
            long: Strip {
                value: duration(percentile(secs, 0.9)),
                note: "1 in 10 requests takes longer".into(),
                bars: small(&long),
            },
            table,
        }
    }

    fn compared(&self, now: &Measure, then: &Measure, name: &str) -> Compared {
        let facts = self.facts;
        let per_day = now.days != then.days;
        let side = |m: &Measure, title: String| {
            let who = |group: Group, list: Vec<(Id, f64)>| {
                list.into_iter()
                    .take(3)
                    .map(|(id, v)| Who {
                        id,
                        name: facts.label(group, id),
                        share: percent(part(v, m.size)),
                    })
                    .collect()
            };
            let p = m.period;
            Side {
                title,
                when: if p.hourly {
                    "24 hours".into()
                } else {
                    format!("{} to {}", full_day(p.t0 / DAY), full_day(p.t1 / DAY - 1))
                },
                mix: m
                    .agent
                    .ranked()
                    .into_iter()
                    .map(|(id, v)| (id, part(v, m.size)))
                    .filter(|e| e.1 > 0.003)
                    .map(|(id, v)| {
                        (
                            id,
                            format!("{} {}", facts.label(Group::Agent, id), percent(v)),
                            v as f32,
                        )
                    })
                    .collect(),
                agents: who(Group::Agent, m.agent.ranked()),
                models: who(Group::Model, m.model.ranked_if(|id| facts.known(id))),
                open: format!(
                    "Main models · {} of {} on open models",
                    percent(part(m.weights.get(OPEN), m.size)),
                    self.unit()
                ),
                shipped: m
                    .projects
                    .ranked()
                    .into_iter()
                    .take(3)
                    .map(|(id, n)| (facts.name(id).into(), number(n)))
                    .collect(),
            }
        };
        let mut lines = Vec::new();
        let mut line =
            |text: &str, whole: bool, value: &dyn Fn(&Measure) -> f64, write: fn(f64) -> String| {
                let share = |m: &Measure| value(m) / if per_day && !whole { m.days } else { 1.0 };
                let (a, b) = (share(then), share(now));
                let top = if a.max(b) > 0.0 { a.max(b) } else { 1.0 };
                lines.push(Line {
                    text: if per_day && !whole {
                        format!("{text} a day")
                    } else {
                        text.into()
                    },
                    then: write(a),
                    now: write(b),
                    bars: [(a / top) as f32, (b / top) as f32],
                    change: if a > 0.0 {
                        change(b / a)
                    } else if b > 0.0 {
                        "new".into()
                    } else {
                        "same".into()
                    },
                });
            };
        let secs = |m: &Measure| m.requests.iter().map(|r| r.secs).collect::<Vec<_>>();
        line("Tokens", false, &|m| m.tokens, tokens);
        line("Time with an agent at work", false, &|m| m.work, duration);
        line(
            "Requests you made",
            false,
            &|m| m.requests.len() as f64,
            number,
        );
        line("Commits", false, &|m| m.commits.len() as f64, number);
        if !now.period.hourly {
            line(
                "File edits by agents",
                false,
                &|m| m.edits.iter().map(|e| e.count).sum(),
                number,
            );
        }
        if !per_day {
            line(
                "Projects shipped to",
                true,
                &|m| m.projects.list.len() as f64,
                number,
            );
        }
        line(
            "Tool calls per request",
            true,
            &|m| {
                tenth(
                    m.requests.iter().map(|r| r.tools).sum::<f64>()
                        / m.requests.len().max(1) as f64,
                )
            },
            number,
        );
        line(
            "Time on one request, typical",
            true,
            &|m| percentile(secs(m), 0.5),
            duration,
        );
        line(
            "Time on one request, longest 1 in 10",
            true,
            &|m| percentile(secs(m), 0.9),
            duration,
        );
        let used = |m: &Measure| {
            m.model
                .ranked_if(|id| facts.known(id))
                .into_iter()
                .filter(|e| part(e.1, m.size) > 0.01)
                .map(|e| e.0)
                .collect::<Vec<_>>()
        };
        let (ids, old) = (used(now), used(then));
        let missing = |list: &[Id], other: &[Id]| {
            list.iter()
                .filter(|id| !other.contains(id))
                .take(6)
                .map(|id| (*id, facts.label(Group::Model, *id)))
                .collect()
        };
        Compared::Full {
            note: if per_day {
                "daily averages, because the periods differ in length"
            } else {
                "two periods of the same length"
            },
            sides: Box::new([side(then, first_up(name)), side(now, "Now".into())]),
            new: missing(&ids, &old),
            gone: missing(&old, &ids),
            lines,
        }
    }

    /// Ribbons from each model to the agents that ran it.
    fn flow(&self, now: &Measure) -> Option<Flow> {
        let facts = self.facts;
        let rows: Vec<&Row> = now
            .rows
            .iter()
            .filter(|r| match self.choice.of {
                Of::All => true,
                Of::Closed => facts.weight(r.model) == CLOSED,
                Of::Open => facts.weight(r.model) == OPEN,
            })
            .collect();
        let all: f64 = rows.iter().map(|r| r.size).sum();
        if all <= 0.0 {
            return None;
        }
        let keep: Vec<Id> = Totals::of(rows.iter().map(|r| (r.model, r.size)))
            .ranked()
            .into_iter()
            .take(9)
            .map(|e| e.0)
            .collect();
        let model = |r: &Row| {
            if keep.contains(&r.model) {
                r.model
            } else {
                OTHER
            }
        };
        let by_model = Totals::of(rows.iter().map(|r| (model(r), r.size)));
        let by_agent = Totals::of(rows.iter().map(|r| (r.agent, r.size)));
        let mut links: HashMap<(Id, Id), f64> = HashMap::new();
        for r in &rows {
            *links.entry((model(r), r.agent)).or_default() += r.size;
        }
        let place = |group: Group, totals: &Totals| {
            let mut y = 0.0;
            let nodes: Vec<Node> = totals
                .ranked()
                .into_iter()
                .map(|(id, v)| {
                    let h = (part(v, all) * 190.0).max(3.0) as f32;
                    let room = h.max(26.0) + 8.0;
                    y += room;
                    let only = |g| (group == g).then_some(id);
                    Node {
                        id,
                        name: facts.label(group, id),
                        share: percent(part(v, all)),
                        y: y - room + (room - h) / 2.0,
                        h,
                        work: (id != OTHER).then(|| {
                            now.period
                                .work(facts, only(Group::Agent), only(Group::Model))
                        }),
                    }
                })
                .collect();
            (nodes, y)
        };
        let ((mut models, left), (mut agents, right)) = (
            place(Group::Model, &by_model),
            place(Group::Agent, &by_agent),
        );
        let height = left.max(right);
        for n in &mut models {
            n.y += (height - left) / 2.0;
        }
        for n in &mut agents {
            n.y += (height - right) / 2.0;
        }
        let mut ribbons = Vec::new();
        let mut filled = vec![0f32; agents.len()];
        for m in &models {
            let mut used = 0.0;
            for (a, filled) in agents.iter().zip(&mut filled) {
                let Some(&v) = links.get(&(m.id, a.id)) else {
                    continue;
                };
                let (h1, h2) = (
                    part(v, by_model.get(m.id)) as f32 * m.h,
                    part(v, by_agent.get(a.id)) as f32 * a.h,
                );
                ribbons.push(Ribbon {
                    agent: a.id,
                    left: [m.y + used, h1],
                    right: [a.y + *filled, h2],
                    dim: self
                        .focus
                        .is_some_and(|f| f.group != Group::Weights && f.id != m.id && f.id != a.id),
                    title: format!("{} in {}", m.name, a.name),
                    amount: format!("{} {}", self.amount(v), self.unit()),
                    share: percent(part(v, all)),
                });
                used += h1;
                *filled += h2;
            }
        }
        Some(Flow {
            height,
            models,
            agents,
            ribbons,
        })
    }

    fn output(&self, now: &Measure) -> Output {
        let (facts, f) = (self.facts, self.focus);
        let shares = |totals: &Totals, write: &dyn Fn(f64) -> String| {
            let list = totals.ranked();
            let top = list.first().map_or(1.0, |e| e.1.max(1.0));
            list.into_iter()
                .take(7)
                .map(|(id, v)| Share {
                    name: facts.name(id).into(),
                    value: write(v),
                    part: (v / top) as f32,
                })
                .collect()
        };
        let commits = Totals::of(
            now.commits
                .iter()
                .filter(|c| facts.commit_in(c, f))
                .map(|c| (c.project, 1.0)),
        );
        let of_agent = f.filter(|f| f.group == Group::Agent);
        let kinds = Totals::of(
            now.edits
                .iter()
                .filter(|e| of_agent.is_none_or(|f| e.agent == f.id))
                .map(|e| (e.kind, e.count)),
        );
        let linked = now.commits.iter().filter(|c| c.agent.is_some()).count();
        Output {
            shipped: shares(&commits, &number),
            linked: (!now.commits.is_empty()).then(|| {
                format!(
                    "{} of {} commits are linked to an agent.",
                    number(linked as f64),
                    number(now.commits.len() as f64)
                )
            }),
            changed: shares(&kinds, &|v| percent(part(v, kinds.sum()))),
        }
    }

    fn models(&self, now: &Measure) -> (Vec<ModelRow>, usize) {
        let facts = self.facts;
        let need = if now.period.hourly {
            5
        } else if now.days <= 7.0 {
            15
        } else {
            40
        };
        let mut since: HashMap<(Id, Id), i64> = HashMap::new();
        for r in &facts.daily {
            since
                .entry((r.agent, r.model))
                .and_modify(|at| *at = r.at.min(*at))
                .or_insert(r.at);
        }
        let mut place: HashMap<(Id, Id), usize> = HashMap::new();
        let mut groups: Vec<Vec<Request>> = Vec::new();
        for r in &now.requests {
            let i = *place.entry((r.agent, r.model)).or_insert_with(|| {
                groups.push(Vec::new());
                groups.len() - 1
            });
            groups[i].push(*r);
        }
        groups.retain(|g| {
            g.len() >= need && facts.known(g[0].model) && facts.request_in(&g[0], self.focus)
        });
        let times = |g: &[Request]| {
            [0.5, 0.9].map(|share| percentile(g.iter().map(|r| r.secs).collect(), share))
        };
        let longest = groups.iter().map(|g| times(g)[1]).fold(60.0, f64::max);
        let agents = Totals::of(groups.iter().map(|g| (g[0].agent, g.len() as f64))).ranked();
        let order = |g: &[Request]| {
            (
                agents.iter().position(|a| a.0 == g[0].agent),
                since.get(&(g[0].agent, g[0].model)).copied().unwrap_or(0),
            )
        };
        groups.sort_by_key(|g| order(g));
        let rows = groups
            .iter()
            .map(|g| {
                let (agent, model, [typical, long]) = (g[0].agent, g[0].model, times(g));
                let calls: f64 = g.iter().map(|r| r.tools).sum();
                ModelRow {
                    agent,
                    model,
                    agent_name: facts.label(Group::Agent, agent),
                    name: facts.label(Group::Model, model),
                    requests: number(g.len() as f64),
                    time: format!("{} to {}", duration(typical), duration(long)),
                    typical: (typical / longest) as f32,
                    long: (long / longest) as f32,
                    calls: number(tenth(calls / g.len() as f64)),
                    failed: if calls > 0.0 {
                        number(tenth(
                            100.0 * g.iter().map(|r| r.failed).sum::<f64>() / calls,
                        ))
                    } else {
                        "—".into()
                    },
                    of_agent: now.period.work(facts, Some(agent), None),
                    work: now.period.work(facts, Some(agent), Some(model)),
                }
            })
            .collect();
        (rows, need)
    }
}

// ---- the calendar ----

pub struct Day {
    pub day: i64,
    pub key: String,
    pub label: String,
    pub then: bool,
    pub now: bool,
    pub off: bool,
    pub heat: f32,
}
pub struct Calendar {
    /// "December 2026", and `2026-12` to compare with all of it.
    pub name: String,
    pub key: String,
    pub blanks: usize,
    pub days: Vec<Day>,
    /// The months before and after, when they have data.
    pub before: Option<i64>,
    pub after: Option<i64>,
}

/// The month with this day.
pub fn calendar(facts: &Facts, p: &Periods, day: i64) -> Calendar {
    let month = date(day).with_day(1).unwrap_or_default();
    let (start, end) = (number_of(month), number_of(month + Months::new(1)));
    let mut used = vec![0f64; (end - start) as usize];
    for r in facts
        .daily
        .iter()
        .filter(|r| (start..end).contains(&(r.at / DAY)))
    {
        used[(r.at / DAY - start) as usize] += r.size;
    }
    let top = used.iter().copied().fold(1.0, f64::max);
    let days = used
        .iter()
        .zip(start..)
        .map(|(used, day)| Day {
            day,
            key: iso(day),
            label: format!("{}, {} tokens", full_day(day), tokens(*used)),
            then: p.then.is_some_and(|t| t.has(day * DAY)),
            now: p.current.has(day * DAY),
            off: day > p.today || day < p.first,
            heat: if *used > 0.0 {
                (0.25 + 0.75 * (used / top).sqrt()) as f32
            } else {
                0.0
            },
        })
        .collect();
    Calendar {
        name: month.format("%B %Y").to_string(),
        key: month.format("%Y-%m").to_string(),
        blanks: month.weekday().num_days_from_monday() as usize,
        days,
        before: (start > p.first).then_some(start - 1),
        after: (end <= p.today).then_some(end),
    }
}

/// The month that the calendar shows first.
pub fn calendar_start(p: &Periods) -> i64 {
    (p.then.unwrap_or(p.current).t1 - DAY).div_euclid(DAY)
}

/// The words on the button: "vs 6 months ago", and the dates.
pub fn compare_label(p: &Periods, vs: &str) -> (String, Option<String>) {
    let vs = valid_vs(vs);
    if vs == "off" {
        return ("Compare".into(), None);
    }
    let preset = PRESETS.iter().find(|x| x.0 == vs);
    let name = preset.map_or(&*p.name, |x| x.1);
    let mut chars = name.chars();
    let lower: String = chars
        .next()
        .map_or_else(String::new, |c| c.to_lowercase().chain(chars).collect());
    let when = p
        .then
        .filter(|t| preset.is_some() && !t.hourly)
        .map(|t| format!("{} to {}", short_day(t.t0 / DAY), full_day(t.t1 / DAY - 1)));
    (format!("vs {lower}"), when)
}
