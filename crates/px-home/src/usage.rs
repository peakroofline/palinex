//! The figures and the chart of Home, made once for each answer and choice.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use chrono::{DateTime, Datelike, Days, Local, Months, NaiveDate, NaiveDateTime, TimeDelta};
use px_ui::chart::{Data, Series};
use px_ui::{Theme, fmt, models};
use rune::Color;

use crate::data::{Hourly, Model, Overview, Status, UsageRow};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Group {
    #[default]
    Agent,
    Model,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Metric {
    #[default]
    Cost,
    Tokens,
}

impl Metric {
    pub fn write(self, value: f64) -> String {
        match self {
            Metric::Cost => fmt::usd(value),
            Metric::Tokens => fmt::compact(value),
        }
    }

    /// Every token that the model processed. Cache reads are most of the work
    /// of a long session, so leaving them out hides whole providers.
    fn of(self, row: &UsageRow) -> f64 {
        match self {
            Metric::Cost => row.cost_usd,
            Metric::Tokens => row.tokens + row.cache_tokens,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Step {
    Hour,
    Day,
    Week,
    Month,
}

impl Step {
    /// Short periods by day, long ones by week or month.
    fn for_days(first: Option<NaiveDate>, last: Option<NaiveDate>) -> Step {
        let (Some(first), Some(last)) = (first, last) else {
            return Step::Day;
        };
        match (last - first).num_days() + 1 {
            ..=92 => Step::Day,
            93..=400 => Step::Week,
            _ => Step::Month,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Step::Hour => "Hour",
            Step::Day => "Day",
            Step::Week => "Week",
            Step::Month => "Month",
        }
    }

    pub fn title(self, metric: Metric) -> String {
        let step = match self {
            Step::Hour => "Hourly",
            Step::Day => "Daily",
            Step::Week => "Weekly",
            Step::Month => "Monthly",
        };
        format!(
            "{step} {}",
            if metric == Metric::Cost {
                "cost"
            } else {
                "processed tokens"
            }
        )
    }

    /// The key of the bar that a day belongs to. Keys sort as text.
    fn bucket(self, day: &str) -> String {
        match self {
            Step::Month => day.chars().take(7).collect(),
            Step::Week => match day.parse::<NaiveDate>() {
                Ok(d) => (d - Days::new(d.weekday().num_days_from_monday().into())).to_string(),
                Err(_) => day.into(),
            },
            Step::Hour | Step::Day => day.into(),
        }
    }

    fn write(self, key: &str) -> String {
        match self {
            Step::Month => format!("{key}-01")
                .parse::<NaiveDate>()
                .map_or_else(|_| key.into(), |d| d.format("%b %Y").to_string()),
            Step::Week => format!("Week of {}", fmt::day(key)),
            Step::Day => fmt::day(key),
            Step::Hour => format!("{} {}", fmt::day(key), key.get(11..).unwrap_or("")),
        }
    }

    /// Every step between the first and the last, so idle time shows as zero.
    fn filled(self, keys: &BTreeSet<String>) -> Vec<String> {
        let day = |key: &String| {
            if self == Step::Month {
                format!("{key}-01")
            } else {
                key.clone()
            }
            .parse::<NaiveDate>()
            .ok()
        };
        let ends = (keys.first().and_then(day), keys.last().and_then(day));
        let (Some(mut at), Some(last)) = ends else {
            return keys.iter().cloned().collect();
        };
        let mut out = Vec::new();
        while at <= last && out.len() < 5000 {
            out.push(if self == Step::Month {
                at.format("%Y-%m").to_string()
            } else {
                at.to_string()
            });
            let next = match self {
                Step::Month => at.checked_add_months(Months::new(1)),
                Step::Week => at.checked_add_days(Days::new(7)),
                _ => at.checked_add_days(Days::new(1)),
            };
            let Some(next) = next else { break };
            at = next;
        }
        out
    }
}

/// "2026-12-20 14:00" in the time zone of this computer. Sorts as text.
fn hour_key(at: DateTime<Local>) -> String {
    at.format("%Y-%m-%d %H:00").to_string()
}

/// Every hour of the window, also the empty ones.
fn hours(keys: &BTreeSet<String>, from: Option<&str>, to: Option<&str>) -> Vec<String> {
    let mut out = keys.clone();
    if let Some((mut at, end)) = from.and_then(fmt::date).zip(to.and_then(fmt::date)) {
        // Steps of real time, so a change to summer time cannot loop or skip.
        while at <= end && out.len() < 5000 {
            out.insert(hour_key(at));
            at += TimeDelta::hours(1);
        }
    } else if let (Some(first), Some(last)) = (keys.first(), keys.last()) {
        let read = |k: &str| NaiveDateTime::parse_from_str(k, "%Y-%m-%d %H:%M").ok();
        if let (Some(mut at), Some(end)) = (read(first), read(last)) {
            while at <= end && out.len() < 5000 {
                out.insert(at.format("%Y-%m-%d %H:00").to_string());
                at += TimeDelta::hours(1);
            }
        }
    }
    out.into_iter().collect()
}

pub struct Agent {
    pub source: String,
    pub label: String,
    pub color: Color,
    pub value: f64,
    pub tokens: f64,
    pub cost: f64,
    pub models: Vec<AgentModel>,
}

pub struct AgentModel {
    pub name: String,
    pub color: Color,
    pub value: f64,
    pub tokens: f64,
    pub cost: f64,
}

pub struct Share {
    pub label: String,
    pub color: Color,
    pub percent: f64,
}

pub struct ModelRow {
    pub model: Model,
    pub color: Color,
    pub value: f64,
    /// Of the largest, 0 to 1.
    pub bar: f64,
}

pub struct TimeRow {
    pub label: String,
    pub agents: Vec<f64>,
    pub cost: f64,
    pub tokens: f64,
}

pub struct Legend {
    pub name: String,
    pub label: String,
    pub color: Color,
}

/// Everything that Home shows about usage, ready to draw.
pub struct Usage {
    pub total: f64,
    pub agents: Vec<Agent>,
    pub shares: Vec<Share>,
    pub models: Vec<ModelRow>,
    pub step: Step,
    pub legend: Vec<Legend>,
    pub chart: Data,
    pub times: Vec<TimeRow>,
    /// Other figures have another number, for `rune::memo`.
    pub version: u64,
}

/// What the figures are made from.
pub struct Input<'a> {
    pub overview: &'a Rc<Overview>,
    pub hourly: Option<&'a Rc<Hourly>>,
    pub status: Option<&'a Rc<Status>>,
    /// The past 24 hours only make sense by the hour.
    pub by_hour: bool,
    pub group: Group,
    pub metric: Metric,
    pub hidden: &'a HashSet<String>,
}

struct Made {
    // The answers themselves, so that no later one can get their address.
    overview: Rc<Overview>,
    hourly: Option<Rc<Hourly>>,
    choice: (bool, bool, Group, Metric, HashSet<String>),
    usage: Rc<Usage>,
}

impl Made {
    fn fits(&self, dark: bool, input: &Input) -> bool {
        let hourly = match (&self.hourly, input.hourly) {
            (Some(a), Some(b)) => Rc::ptr_eq(a, b),
            (a, b) => a.is_none() && b.is_none(),
        };
        let c = &self.choice;
        // The status changes with every scan, but the names in it seldom do.
        let names = || {
            self.usage.agents.iter().all(|a| {
                input
                    .status
                    .map_or(a.source.as_str(), |s| s.label(&a.source))
                    == a.label
            })
        };
        hourly
            && Rc::ptr_eq(&self.overview, input.overview)
            && names()
            && (c.0, c.1, c.2, c.3) == (dark, input.by_hour, input.group, input.metric)
            && c.4 == *input.hidden
    }
}

/// The figures of these answers. Made again only when something changed.
pub fn usage(t: &Theme, input: Input) -> Rc<Usage> {
    // Only a cache: the same input always gives the same figures.
    thread_local! { static LAST: RefCell<(u64, Option<Made>)> = const { RefCell::new((0, None)) }; }
    LAST.with_borrow_mut(|(count, last)| {
        if let Some(made) = last.as_ref().filter(|m| m.fits(t.dark, &input)) {
            return made.usage.clone();
        }
        *count += 1;
        let usage = Rc::new(make(t, &input, *count));
        *last = Some(Made {
            overview: input.overview.clone(),
            hourly: input.hourly.cloned(),
            choice: (
                t.dark,
                input.by_hour,
                input.group,
                input.metric,
                input.hidden.clone(),
            ),
            usage: usage.clone(),
        });
        usage
    })
}

fn make(t: &Theme, input: &Input, version: u64) -> Usage {
    let (overview, metric) = (input.overview, input.metric);
    let label = |source: &str| {
        input
            .status
            .map_or_else(|| source.to_string(), |s| s.label(source).to_string())
    };
    let agents = agents(t, overview, metric, &label);

    let mut models: Vec<ModelRow> = overview
        .top_models
        .iter()
        .map(|m| ModelRow {
            value: if metric == Metric::Cost {
                m.estimated_cost_usd
            } else {
                m.all_tokens()
            },
            color: models::color(t.dark, &m.model),
            model: m.clone(),
            bar: 0.0,
        })
        .collect();
    let total = models.iter().map(|m| m.value).sum();
    models.sort_by(|a, b| {
        b.value
            .total_cmp(&a.value)
            .then(b.model.all_tokens().total_cmp(&a.model.all_tokens()))
    });
    let peak = models.first().map_or(0.0, |m| m.value);
    for m in &mut models {
        m.bar = if peak > 0.0 && m.value > 0.0 {
            (m.value / peak).max(0.02)
        } else {
            0.0
        };
    }

    let by_hour: Vec<UsageRow>;
    let (rows, step) = if input.by_hour {
        by_hour = input
            .hourly
            .map(|h| {
                h.rows
                    .iter()
                    .map(|r| UsageRow {
                        day: fmt::date(&r.day).map_or_else(|| r.day.clone(), hour_key),
                        ..r.clone()
                    })
                    .collect()
            })
            .unwrap_or_default();
        (&by_hour, Step::Hour)
    } else {
        let days = || {
            overview
                .daily_usage
                .iter()
                .filter_map(|r| r.day.parse::<NaiveDate>().ok())
        };
        (
            &overview.daily_usage,
            Step::for_days(days().min(), days().max()),
        )
    };

    let (legend, chart) = chart(t, rows, step, input, &label);
    let mut times: BTreeMap<String, TimeRow> = BTreeMap::new();
    for row in rows {
        let entry = times
            .entry(step.bucket(&row.day))
            .or_insert_with_key(|key| TimeRow {
                label: step.write(key),
                agents: vec![0.0; agents.len()],
                cost: 0.0,
                tokens: 0.0,
            });
        if let Some(i) = agents.iter().position(|a| a.source == row.source) {
            entry.agents[i] += metric.of(row);
        }
        entry.cost += row.cost_usd;
        entry.tokens += row.tokens + row.cache_tokens;
    }

    let shares = shares(overview, metric, &agents);
    Usage {
        total,
        agents,
        shares,
        models,
        step,
        legend,
        chart,
        times: times.into_values().rev().collect(),
        version,
    }
}

/// Usage of each agent, largest first.
fn agents(
    t: &Theme,
    overview: &Overview,
    metric: Metric,
    label: &dyn Fn(&str) -> String,
) -> Vec<Agent> {
    let mut agents: Vec<Agent> = Vec::new();
    for row in &overview.daily_usage {
        let at = agents
            .iter()
            .position(|a| a.source == row.source)
            .unwrap_or_else(|| {
                agents.push(Agent {
                    source: row.source.clone(),
                    label: label(&row.source),
                    color: t.agent(&row.source),
                    value: 0.0,
                    tokens: 0.0,
                    cost: 0.0,
                    models: Vec::new(),
                });
                agents.len() - 1
            });
        let agent = &mut agents[at];
        let (value, tokens) = (metric.of(row), row.tokens + row.cache_tokens);
        agent.value += value;
        agent.tokens += tokens;
        agent.cost += row.cost_usd;
        let at = agent
            .models
            .iter()
            .position(|m| m.name == row.model)
            .unwrap_or_else(|| {
                agent.models.push(AgentModel {
                    name: row.model.clone(),
                    color: models::color(t.dark, &row.model),
                    value: 0.0,
                    tokens: 0.0,
                    cost: 0.0,
                });
                agent.models.len() - 1
            });
        let model = &mut agent.models[at];
        model.value += value;
        model.tokens += tokens;
        model.cost += row.cost_usd;
    }
    agents.retain(|a| a.tokens > 0.0 || a.cost > 0.0);
    agents.sort_by(|a, b| b.value.total_cmp(&a.value));
    for a in &mut agents {
        a.models.sort_by(|x, y| y.value.total_cmp(&x.value));
    }
    agents
}

fn shares(o: &Overview, metric: Metric, agents: &[Agent]) -> Vec<Share> {
    let parts: Vec<(String, f64, Color)> = match metric {
        Metric::Cost => agents
            .iter()
            .map(|a| (a.label.clone(), a.value, a.color))
            .collect(),
        Metric::Tokens => [
            ("Cached input", o.total_cache_read_tokens, 0x5b9bbd),
            ("Cache writes", o.total_cache_write_tokens, 0x8c7bd1),
            ("Uncached input", o.total_input_tokens, 0x4d9f8a),
            ("Output", o.total_output_tokens, 0xd97757),
        ]
        .map(|(label, value, color)| (label.to_string(), value, Color::srgb(color)))
        .into(),
    };
    let total: f64 = parts.iter().map(|p| p.1).sum();
    parts
        .into_iter()
        .filter(|p| p.1 > 0.0)
        .map(|(label, value, color)| Share {
            label,
            color,
            percent: value / total * 100.0,
        })
        .collect()
}

const OTHER: &str = "Other";

fn chart(
    t: &Theme,
    rows: &[UsageRow],
    step: Step,
    input: &Input,
    label: &dyn Fn(&str) -> String,
) -> (Vec<Legend>, Data) {
    let metric = input.metric;
    let name_of = |row: &UsageRow| match input.group {
        Group::Agent => row.source.clone(),
        Group::Model => models::base_model(&row.model).to_string(),
    };
    let mut totals: Vec<(String, f64)> = Vec::new();
    for row in rows {
        let name = name_of(row);
        match totals.iter_mut().find(|t| t.0 == name) {
            Some(t) => t.1 += metric.of(row),
            None => totals.push((name, metric.of(row))),
        }
    }
    totals.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut names: Vec<String> = totals.into_iter().map(|t| t.0).collect();
    // Agents are few, so all are shown. Models have a limit, so that the
    // legend stays readable.
    if input.group == Group::Model {
        let many = names.len() > 8;
        if many {
            names.truncate(7);
        }
        names = models::grouped(names);
        if many {
            names.push(OTHER.into());
        }
    }

    let place: HashMap<&str, usize> = names
        .iter()
        .enumerate()
        .map(|(i, n)| (n.as_str(), i))
        .collect();
    let mut keys = BTreeSet::new();
    let mut values: HashMap<(String, usize), f64> = HashMap::new();
    for row in rows {
        let key = step.bucket(&row.day);
        if let Some(i) = place
            .get(name_of(row).as_str())
            .or_else(|| place.get(OTHER))
        {
            *values.entry((key.clone(), *i)).or_default() += metric.of(row);
        }
        keys.insert(key);
    }
    let keys = match step {
        Step::Hour => hours(
            &keys,
            input.hourly.and_then(|h| h.window_from.as_deref()),
            input.hourly.and_then(|h| h.window_to.as_deref()),
        ),
        step => step.filled(&keys),
    };

    let legend: Vec<Legend> = names
        .iter()
        .map(|name| match input.group {
            Group::Agent => Legend {
                label: label(name),
                color: t.agent(name),
                name: name.clone(),
            },
            Group::Model => Legend {
                label: name.clone(),
                color: models::color(t.dark, name),
                name: name.clone(),
            },
        })
        .collect();
    let series = legend
        .iter()
        .enumerate()
        .filter(|(_, l)| !input.hidden.contains(&l.name))
        .map(|(i, l)| Series {
            name: l.label.clone(),
            color: l.color,
            values: keys
                .iter()
                .map(|k| values.get(&(k.clone(), i)).copied().unwrap_or(0.0) as f32)
                .collect(),
        })
        .collect();
    let format: Rc<dyn Fn(f32) -> String> = match metric {
        Metric::Cost => Rc::new(|v| fmt::usd(v.into())),
        Metric::Tokens => Rc::new(fmt::compact),
    };
    (
        legend,
        Data {
            labels: keys.iter().map(|k| step.write(k)).collect(),
            series,
            format,
        },
    )
}

/// "64.0%", or "<0.1%" for a share that would read as nothing.
pub fn share(value: f64, total: f64) -> String {
    let percent = if total > 0.0 {
        value / total * 100.0
    } else {
        0.0
    };
    if percent > 0.0 && percent < 0.1 {
        "<0.1%".into()
    } else {
        format!("{percent:.1}%")
    }
}

/// The dates of the period in words.
pub fn period_dates(range: &str, custom: Option<&(String, String)>, today: NaiveDate) -> String {
    match dates(range, custom, today) {
        _ if range == "24h" => "Rolling last 24 hours · exact timestamps".into(),
        Some((from, to)) => format!("{from} → {to} · UTC calendar days"),
        None if range == "custom" => "Custom range · UTC calendar days".into(),
        None => "All recorded dates · UTC calendar days".into(),
    }
}

fn dates(
    range: &str,
    custom: Option<&(String, String)>,
    today: NaiveDate,
) -> Option<(String, String)> {
    let back = |days: u64| Some(((today - Days::new(days)).to_string(), today.to_string()));
    match range {
        "24h" => back(1),
        "7d" => back(6),
        "30d" => back(29),
        "90d" => back(89),
        "365d" => back(364),
        "custom" => custom.map(|(a, b)| {
            if a > b {
                (b.clone(), a.clone())
            } else {
                (a.clone(), b.clone())
            }
        }),
        _ => None,
    }
}

/// The period as the detail panel names it.
pub fn scope(range: &str, custom: Option<&(String, String)>, today: NaiveDate) -> String {
    let name = match range {
        "24h" => "Last 24 hours",
        "7d" => "Last 7 days",
        "30d" => "Last 30 days",
        "90d" => "Last 90 days",
        "365d" => "Last 365 days",
        "custom" => "Custom range",
        _ => return "Scope: All time".into(),
    };
    let (from, to) = dates(range, custom, today).unwrap_or(("…".into(), "…".into()));
    format!("Scope: {name} ({from} → {to} UTC)")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(day: &str, source: &str, model: &str, tokens: f64, cost: f64) -> UsageRow {
        UsageRow {
            day: day.into(),
            source: source.into(),
            model: model.into(),
            tokens,
            cache_tokens: 0.0,
            cost_usd: cost,
        }
    }

    fn overview(rows: Vec<UsageRow>) -> Rc<Overview> {
        Rc::new(Overview {
            daily_usage: rows,
            ..Default::default()
        })
    }

    fn of(overview: &Rc<Overview>, group: Group, metric: Metric, hidden: &[&str]) -> Usage {
        let hidden = hidden.iter().map(|h| h.to_string()).collect();
        let input = Input {
            overview,
            hourly: None,
            status: None,
            by_hour: false,
            group,
            metric,
            hidden: &hidden,
        };
        make(&Theme::build(true, false), &input, 1)
    }

    #[test]
    fn long_periods_use_weeks_that_start_on_monday_and_show_idle_ones() {
        let o = overview(vec![
            row("2026-08-31", "a", "m", 10.0, 1.0),
            row("2026-12-20", "a", "m", 10.0, 2.0),
        ]);
        let u = of(&o, Group::Agent, Metric::Cost, &[]);
        assert_eq!(u.step, Step::Week);
        // Aug 31 is a Monday; Dec 20 is a Sunday, so its week starts on Dec 14.
        assert_eq!(u.chart.labels.first().unwrap(), "Week of Aug 31");
        assert_eq!(u.chart.labels.last().unwrap(), "Week of Dec 14");
        assert_eq!(u.chart.labels.len(), 16);
        assert_eq!(u.chart.series[0].values.iter().sum::<f32>(), 3.0);
        assert_eq!(u.times.len(), 2, "the table leaves idle weeks out");
        assert_eq!(u.times[0].label, "Week of Dec 14", "newest first");
    }

    #[test]
    fn a_hidden_agent_leaves_the_chart_but_not_the_figures() {
        let o = overview(vec![
            row("2026-12-01", "a", "m", 10.0, 1.0),
            row("2026-12-01", "b", "n", 90.0, 0.5),
        ]);
        let u = of(&o, Group::Agent, Metric::Cost, &["a"]);
        assert_eq!(
            u.chart
                .series
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            ["b"]
        );
        assert_eq!(
            u.agents
                .iter()
                .map(|a| a.source.as_str())
                .collect::<Vec<_>>(),
            ["a", "b"]
        );
        let by_tokens = of(&o, Group::Agent, Metric::Tokens, &[]);
        assert_eq!(by_tokens.agents[0].source, "b");
    }

    #[test]
    fn models_after_the_seventh_become_other() {
        let rows = (0..10)
            .map(|i| {
                row(
                    "2026-12-01",
                    "a",
                    &format!("model{i}x"),
                    1.0,
                    10.0 - f64::from(i),
                )
            })
            .collect();
        let u = of(&overview(rows), Group::Model, Metric::Cost, &[]);
        assert_eq!(u.legend.len(), 8);
        assert_eq!(u.legend.last().unwrap().name, "Other");
        assert_eq!(u.chart.series.last().unwrap().values, [3.0 + 2.0 + 1.0]);
    }

    #[test]
    fn hours_without_usage_are_in_the_window() {
        let all = hours(
            &BTreeSet::new(),
            Some("2026-12-24T08:00:00Z"),
            Some("2026-12-25T08:00:00Z"),
        );
        assert_eq!(all.len(), 25);
    }

    #[test]
    fn periods_read_as_in_the_dashboard() {
        let today = "2026-12-25".parse().unwrap();
        assert_eq!(
            period_dates("7d", None, today),
            "2026-12-19 → 2026-12-25 · UTC calendar days"
        );
        assert_eq!(
            period_dates("all", None, today),
            "All recorded dates · UTC calendar days"
        );
        assert_eq!(
            scope("30d", None, today),
            "Scope: Last 30 days (2026-11-26 → 2026-12-25 UTC)"
        );
        assert_eq!(
            [share(0.0004, 1.0), share(0.64, 1.0), share(0.0, 0.0)],
            ["<0.1%", "64.0%", "0.0%"]
        );
    }
}
