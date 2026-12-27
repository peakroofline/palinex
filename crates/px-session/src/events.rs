//! From recorded events to the rows of the transcript. `Part` does all of it
//! while it is read from JSON, away from the UI thread, once per event.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;

use px_ui::fmt;
use serde::Deserialize;

use crate::calls;

/// A message shows this much before "Show all".
const LONG: usize = 2400;

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Session {
    pub id: String,
    pub source_name: String,
    pub project_id: Option<i64>,
    pub project_name: Option<String>,
    pub title: Option<String>,
    pub primary_model: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub estimated_cost_usd: f64,
    pub unpriced: bool,
    pub parent_kind: Option<String>,
    pub child_count: i64,
    pub continued_count: i64,
}

impl Session {
    pub fn heading(&self) -> String {
        heading(self.title.as_deref().unwrap_or(&self.id))
    }

    /// Dollars, and what is missing from them.
    pub fn cost(&self) -> String {
        match (self.unpriced, self.estimated_cost_usd) {
            (true, cost) if cost > 0.0 => fmt::usd(cost) + "+",
            (true, _) => "no price".into(),
            (false, cost) => fmt::usd(cost),
        }
    }

    pub fn cost_help(&self) -> &'static str {
        if self.unpriced {
            "Some tokens are of a model without a known price. They are not in this cost."
        } else {
            "Estimate at API list prices, not your bill."
        }
    }

    pub fn children_label(&self) -> String {
        let later = self.continued_count;
        let agents = self.child_count - later;
        let mut parts = Vec::new();
        if agents > 0 {
            parts.push(fmt::count(agents, "subagent"));
        }
        if later > 0 {
            parts.push(format!("continued in {}", fmt::count(later, "session")));
        }
        parts.join(", ")
    }
}

/// A title as plain text.
pub fn heading(title: &str) -> String {
    let plain = title
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&amp;", "&");
    plain.replace('`', "").trim().to_string()
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Parent {
    pub id: String,
    pub source_name: String,
    pub title: Option<String>,
}

/// The session without its events.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub session: Session,
    pub cwd: Option<String>,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub git_branch: Option<String>,
    pub git_commit: Option<String>,
    pub git_source: Option<String>,
    pub parent: Option<Parent>,
    pub children: Vec<Session>,
    pub event_total: i64,
}

impl Facts {
    pub fn tokens(&self) -> String {
        let cached = self.cache_read_tokens + self.cache_write_tokens;
        let total = self.session.input_tokens + self.session.output_tokens + cached;
        if total == 0 {
            return "no tokens recorded".into();
        }
        let share = if cached > 0 {
            format!(" ({}% cached)", 100 * cached / total)
        } else {
            String::new()
        };
        format!("{} tokens{share}", fmt::compact(total as f64))
    }

    pub fn duration(&self) -> String {
        duration(
            ms(self.session.ended_at.as_deref())
                .zip(ms(self.session.started_at.as_deref()))
                .map(|(end, start)| end - start),
        )
    }

    pub fn git(&self) -> String {
        let commit = self
            .git_commit
            .as_deref()
            .map(|c| c.chars().take(8).collect::<String>());
        [self.git_branch.clone(), commit]
            .into_iter()
            .flatten()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" @ ")
    }

    pub fn git_help(&self) -> &'static str {
        match self.git_source.as_deref() {
            Some("observed") => "Read from the folder during a scan, soon after the session",
            Some("t3_code") => "Recorded by T3 Code",
            _ => "Recorded by the agent",
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Event {
    pub id: i64,
    pub seq: i64,
    pub timestamp: Option<String>,
    pub role: String,
    pub event_type: String,
    pub content: Option<String>,
    pub tool_name: Option<String>,
    pub is_error: bool,
    pub is_cut: bool,
    pub full_len: Option<i64>,
    pub tool_call_id: Option<String>,
    /// The file of a call, when `content` ends before its name.
    pub target_path: Option<String>,
}

/// The text of an event: all of it, or its start.
#[derive(Clone, Debug)]
pub struct Body {
    pub event: i64,
    pub text: Arc<str>,
    pub cut: bool,
    pub full_len: Option<i64>,
}

#[derive(Debug)]
pub struct Item {
    /// Unique in the session, and the same after the session grows.
    pub key: String,
    pub seq: i64,
    /// Changes when the row must be built again.
    pub hash: u64,
    /// Height of the closed row before it is measured.
    pub estimate: f32,
    pub kind: Kind,
}

#[derive(Debug)]
pub enum Kind {
    Message(Message),
    Note(Note),
    Call(Box<Call>),
}

#[derive(Debug)]
pub struct Message {
    pub user: bool,
    pub role: String,
    pub time: String,
    pub error: bool,
    pub text: Arc<str>,
    /// The start of a long text.
    pub short: Option<Arc<str>>,
    pub body: Body,
}

#[derive(Debug)]
pub struct Note {
    pub label: String,
    pub text: Arc<str>,
    pub thinking: bool,
    pub body: Body,
}

#[derive(Debug)]
pub struct Call {
    pub name: String,
    pub kind: &'static str,
    pub text: String,
    pub failed: bool,
    pub took: String,
    pub time: String,
    /// How many calls started at the same time, on the first of them.
    pub together: usize,
    /// The first and the last row of calls in a row.
    pub first: bool,
    pub last: bool,
    pub call: Option<Body>,
    pub result: Option<Body>,
    pub result_seq: i64,
    /// Subagents that this call started: id and title.
    pub children: Vec<(String, String)>,
}

impl Item {
    pub fn call(&self) -> Option<&Call> {
        match &self.kind {
            Kind::Call(c) => Some(c),
            _ => None,
        }
    }

    pub fn covers(&self, seq: i64) -> bool {
        self.seq == seq || self.call().is_some_and(|c| c.result_seq == seq)
    }

    pub fn is_user_turn(&self) -> bool {
        matches!(&self.kind, Kind::Message(m) if m.user)
    }

    fn sealed(mut self) -> Arc<Self> {
        let mut h = DefaultHasher::new();
        let body = |b: &Body, h: &mut DefaultHasher| {
            b.text.hash(h);
            b.cut.hash(h);
            b.full_len.hash(h);
        };
        match &self.kind {
            Kind::Message(m) => {
                m.role.hash(&mut h);
                m.text.hash(&mut h);
                m.error.hash(&mut h);
                body(&m.body, &mut h);
            }
            Kind::Note(n) => {
                n.label.hash(&mut h);
                n.text.hash(&mut h);
                body(&n.body, &mut h);
            }
            Kind::Call(c) => {
                (
                    &c.name,
                    &c.text,
                    c.failed,
                    &c.took,
                    c.together,
                    c.first,
                    c.last,
                    &c.children,
                )
                    .hash(&mut h);
                for b in [&c.call, &c.result].into_iter().flatten() {
                    body(b, &mut h);
                }
            }
        }
        self.hash = h.finish();
        self.estimate = match &self.kind {
            Kind::Message(m) => {
                let shown = m.short.as_ref().unwrap_or(&m.text);
                let lines: usize = shown.lines().map(|l| 1 + l.len() / 92).sum();
                58.0 + 23.0 * lines as f32 + if m.short.is_some() { 26.0 } else { 0.0 }
            }
            Kind::Note(_) => 44.0,
            Kind::Call(c) => {
                28.0 + if c.first { 8.0 } else { 0.0 }
                    + if c.last { 9.0 } else { 0.0 }
                    + if c.together > 1 { 20.0 } else { 0.0 }
                    + 22.0 * c.children.len() as f32
            }
        };
        Arc::new(self)
    }
}

/// Some events in a row, ready to show.
#[derive(Debug, Deserialize)]
#[serde(from = "Detail")]
pub struct Part {
    pub facts: Facts,
    pub items: Vec<Arc<Item>>,
    pub offset: i64,
    /// How many events it holds.
    pub count: i64,
    pub first_event: Option<i64>,
    /// Results of later parts that calls of this part already show.
    pub claimed: HashSet<i64>,
    /// Some call has no result yet.
    pub waits: bool,
}

/// The answer of the API. Flat, because `serde(flatten)` would copy it twice.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Detail {
    session: Session,
    cwd: Option<String>,
    cache_read_tokens: i64,
    cache_write_tokens: i64,
    git_branch: Option<String>,
    git_commit: Option<String>,
    git_source: Option<String>,
    parent: Option<Parent>,
    children: Vec<Session>,
    event_total: i64,
    event_offset: i64,
    events: Vec<Event>,
    later_results: Vec<Event>,
}

impl From<Detail> for Part {
    fn from(d: Detail) -> Self {
        let (count, first_event) = (d.events.len() as i64, d.events.first().map(|e| e.id));
        let here: HashSet<i64> = d.events.iter().map(|e| e.id).collect();
        let facts = Facts {
            session: d.session,
            cwd: d.cwd,
            cache_read_tokens: d.cache_read_tokens,
            cache_write_tokens: d.cache_write_tokens,
            git_branch: d.git_branch,
            git_commit: d.git_commit,
            git_source: d.git_source,
            parent: d.parent,
            children: d.children,
            event_total: d.event_total,
        };
        let (items, used) = build(&facts, &d.events, &d.later_results);
        let waits = items
            .iter()
            .any(|i| i.call().is_some_and(|c| c.result.is_none()));
        Part {
            facts,
            items,
            offset: d.event_offset,
            count,
            first_event,
            claimed: used.difference(&here).copied().collect(),
            waits,
        }
    }
}

fn ms(time: Option<&str>) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(time?)
        .ok()
        .map(|t| t.timestamp_millis())
}

pub fn duration(ms: Option<i64>) -> String {
    let Some(ms) = ms.filter(|ms| *ms > 0) else {
        return String::new();
    };
    let s = ms as f64 / 1000.0;
    if s < 10.0 {
        return format!("{s:.1} s");
    }
    let whole = s.round() as i64;
    if s < 60.0 {
        return format!("{whole} s");
    }
    let minutes = (s / 60.0).round() as i64;
    if minutes < 60 {
        if s < 600.0 && whole % 60 != 0 {
            return format!("{} min {} s", whole / 60, whole % 60);
        }
        return format!("{minutes} min");
    }
    if minutes < 60 * 48 {
        return if minutes % 60 == 0 {
            format!("{} h", minutes / 60)
        } else {
            format!("{} h {} min", minutes / 60, minutes % 60)
        };
    }
    format!("{} days", (minutes as f64 / 1440.0).round())
}

fn body(e: &Event) -> Body {
    Body {
        event: e.id,
        text: e.content.as_deref().unwrap_or("").into(),
        cut: e.is_cut,
        full_len: e.full_len,
    }
}

/// Agents put their own text around a request. The first value is that text.
pub fn split_context(text: &str) -> (String, String) {
    let mut rest = text.trim_start();
    let mut context: Vec<&str> = Vec::new();
    loop {
        if rest.starts_with("# AGENTS.md instructions")
            && let Some(at) = rest.find("</INSTRUCTIONS>")
        {
            context.push(&rest[..at + 15]);
            rest = rest[at + 15..].trim_start();
            continue;
        }
        let Some((tag, open)) = open_tag(rest) else {
            break;
        };
        let close = format!("</{tag}>");
        let end = rest.find(&close);
        if tag.eq_ignore_ascii_case("user_request") || tag.eq_ignore_ascii_case("user_query") {
            let after = end.map_or("", |e| rest[e + close.len()..].trim());
            if !after.is_empty() {
                context.push(after);
            }
            rest = rest[open..end.unwrap_or(rest.len())].trim();
            continue;
        }
        let Some(end) = end else {
            context.push(rest);
            rest = "";
            break;
        };
        context.push(&rest[..end + close.len()]);
        rest = rest[end + close.len()..].trim_start();
    }
    (context.join("\n"), rest.to_string())
}

/// The name and the length of a tag such as `<system-reminder>` at the start.
/// Only names with `-` or `_`: those are not HTML.
fn open_tag(text: &str) -> Option<(&str, usize)> {
    let inner = text.strip_prefix('<')?;
    let name = &inner
        [..inner.find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '-')))?];
    let named =
        name.starts_with(|c: char| c.is_ascii_alphabetic()) && name[1..].contains(['-', '_']);
    let after = &inner[name.len()..];
    if !named || !(after.starts_with('>') || after.starts_with(char::is_whitespace)) {
        return None;
    }
    Some((name, 1 + name.len() + after.find('>')? + 1))
}

/// A cut message can still have all that the user typed.
fn has_whole_request(text: &str) -> bool {
    let text = text.trim_start();
    ["<user_request>", "<user_query>"].iter().any(|tag| {
        text.get(..tag.len())
            .is_some_and(|t| t.eq_ignore_ascii_case(tag))
            && text.to_lowercase().contains(&tag.replace('<', "</"))
    })
}

fn start_of(text: &str) -> Option<Arc<str>> {
    let (cut, _) = text.char_indices().nth(LONG)?;
    Some(format!("{}\n…", &text[..cut]).into())
}

/// The first item with a result for each call, and the ids of all results used.
fn build(facts: &Facts, events: &[Event], later: &[Event]) -> (Vec<Arc<Item>>, HashSet<i64>) {
    let cwd = facts.cwd.as_deref().unwrap_or("");
    let results: Vec<&Event> = events
        .iter()
        .chain(later)
        .filter(|e| e.event_type == "tool_result")
        .collect();
    let mut by_id: HashMap<&str, Vec<&Event>> = HashMap::new();
    for r in &results {
        if let Some(id) = r.tool_call_id.as_deref().filter(|id| !id.is_empty()) {
            by_id.entry(id).or_default().push(r);
        }
    }
    let mut without_id: Vec<&Event> = results
        .iter()
        .copied()
        .filter(|r| r.tool_call_id.as_deref().unwrap_or("").is_empty())
        .collect();
    let mut used: HashSet<i64> = HashSet::new();
    let mut result_of = |call: &Event| -> Option<Event> {
        let found = match call.tool_call_id.as_deref().filter(|id| !id.is_empty()) {
            // Some agents use an id more than once in a session.
            Some(id) => *by_id
                .get(id)?
                .iter()
                .find(|r| !used.contains(&r.id) && r.seq > call.seq)?,
            // Older logs have no ids: take the next result of the same tool.
            None => {
                let at = without_id.iter().position(|r| {
                    r.seq > call.seq && (r.tool_name.is_none() || r.tool_name == call.tool_name)
                })?;
                without_id.remove(at)
            }
        };
        used.insert(found.id);
        Some(found.clone())
    };

    let mut items: Vec<Item> = Vec::with_capacity(events.len());
    // (item, start, end) of each call that can start a subagent.
    let mut spawns: Vec<(usize, Option<i64>, Option<i64>)> = Vec::new();
    let mut batch: Vec<usize> = Vec::new();
    let mut in_group = false;
    let end_batch = |batch: &mut Vec<usize>, items: &mut Vec<Item>| {
        if batch.len() > 1
            && let Kind::Call(c) = &mut items[batch[0]].kind
        {
            c.together = batch.len();
        }
        batch.clear();
    };
    let end_group = |in_group: &mut bool, items: &mut Vec<Item>| {
        if *in_group && let Some(Kind::Call(c)) = items.last_mut().map(|i| &mut i.kind) {
            c.last = true;
        }
        *in_group = false;
    };
    let mut claimed_here: HashSet<i64> = HashSet::new();
    for e in events {
        let text = e.content.as_deref().unwrap_or("");
        let row = |key: String, kind: Kind| Item {
            key,
            seq: e.seq,
            hash: 0,
            estimate: 0.0,
            kind,
        };
        if e.event_type == "tool_use" {
            let result = result_of(e);
            if let Some(r) = &result {
                claimed_here.insert(r.id);
            }
            let file = e.target_path.as_deref();
            let s = calls::summarize(e.tool_name.as_deref().unwrap_or(""), text, cwd, file);
            let (start, end) = (
                ms(e.timestamp.as_deref()),
                ms(result.as_ref().and_then(|r| r.timestamp.as_deref())),
            );
            if s.kind == "Agent" {
                spawns.push((items.len(), start, end));
            }
            batch.push(items.len());
            items.push(row(
                format!("c{}", e.seq),
                Kind::Call(Box::new(Call {
                    name: e.tool_name.clone().unwrap_or_else(|| "tool".into()),
                    kind: s.kind,
                    text: s.text,
                    failed: e.is_error || result.as_ref().is_some_and(|r| r.is_error),
                    took: duration(end.zip(start).map(|(end, start)| end - start)),
                    time: e.timestamp.as_deref().map(fmt::time).unwrap_or_default(),
                    together: 0,
                    first: !in_group,
                    last: false,
                    call: Some(body(e)),
                    result_seq: result.as_ref().map_or(-1, |r| r.seq),
                    result: result.as_ref().map(body),
                    children: Vec::new(),
                })),
            ));
            in_group = true;
            continue;
        }
        end_batch(&mut batch, &mut items);
        if e.event_type == "tool_result" || e.role == "tool" {
            // A result whose call is not in this part.
            if !claimed_here.contains(&e.id) {
                items.push(row(
                    format!("c{}", e.seq),
                    Kind::Call(Box::new(Call {
                        name: e.tool_name.clone().unwrap_or_else(|| "Result".into()),
                        kind: "",
                        text: calls::one_line(text),
                        failed: e.is_error,
                        took: String::new(),
                        time: e.timestamp.as_deref().map(fmt::time).unwrap_or_default(),
                        together: 0,
                        first: !in_group,
                        last: false,
                        call: None,
                        result: Some(body(e)),
                        result_seq: e.seq,
                        children: Vec::new(),
                    })),
                ));
                in_group = true;
            }
            continue;
        }
        end_group(&mut in_group, &mut items);
        let note = |key: String, label: &str, text: &str, thinking: bool| {
            row(
                key,
                Kind::Note(Note {
                    label: label.into(),
                    text: text.into(),
                    thinking,
                    body: body(e),
                }),
            )
        };
        if e.event_type != "message" {
            let thinking = e.event_type == "thinking";
            items.push(note(
                format!("e{}", e.seq),
                if thinking { "Thinking" } else { &e.event_type },
                text,
                thinking,
            ));
            continue;
        }
        let (context, text) = if e.role == "assistant" {
            (String::new(), text.to_string())
        } else {
            split_context(text)
        };
        if !context.is_empty() {
            items.push(note(
                format!("x{}", e.seq),
                "Context added by the agent",
                &context,
                false,
            ));
        }
        if !text.is_empty() || context.is_empty() {
            let mut body = body(e);
            if body.cut && has_whole_request(&body.text) {
                body.cut = false;
            }
            let short = start_of(&text).or_else(|| body.cut.then(|| format!("{text}\n…").into()));
            items.push(row(
                format!("e{}", e.seq),
                Kind::Message(Message {
                    user: e.role == "user",
                    role: match e.role.as_str() {
                        "" => "event".into(),
                        role => role.to_uppercase(),
                    },
                    time: e.timestamp.as_deref().map(fmt::time).unwrap_or_default(),
                    error: e.is_error,
                    text: text.into(),
                    short,
                    body,
                }),
            ));
        }
    }
    end_batch(&mut batch, &mut items);
    end_group(&mut in_group, &mut items);
    link_children(&facts.children, &spawns, &mut items);
    (items.into_iter().map(Item::sealed).collect(), used)
}

/// Which subagent a call started: the call or its result names it, or the
/// subagent started while the call ran.
fn link_children(
    children: &[Session],
    spawns: &[(usize, Option<i64>, Option<i64>)],
    items: &mut [Item],
) {
    // A tool call does not start the later sessions of a thread.
    let mut free: Vec<&Session> = children
        .iter()
        .filter(|c| c.parent_kind.as_deref() != Some("thread"))
        .collect();
    for by_name in [true, false] {
        for (at, start, end) in spawns {
            let Kind::Call(call) = &mut items[*at].kind else {
                continue;
            };
            let found: Vec<usize> = if by_name {
                let names = |c: &Session| {
                    let raw = c.id.rsplit([':', '/']).next().unwrap_or("");
                    let raw = raw.strip_prefix("agent-").unwrap_or(raw);
                    raw.len() >= 6
                        && [&call.call, &call.result]
                            .into_iter()
                            .flatten()
                            .any(|b| b.text.contains(raw))
                };
                (0..free.len()).filter(|i| names(free[*i])).collect()
            } else {
                let Some(from) = start.filter(|_| call.children.is_empty()).map(|t| t - 1000)
                else {
                    continue;
                };
                let to = end.unwrap_or(0).max(from + 60_000);
                let started = |i: usize| {
                    ms(free[i].started_at.as_deref()).filter(|t| (from..=to).contains(t))
                };
                (0..free.len())
                    .filter(|i| started(*i).is_some())
                    .min_by_key(|i| started(*i))
                    .into_iter()
                    .collect()
            };
            for i in found.into_iter().rev() {
                let child = free.remove(i);
                call.children.insert(0, (child.id.clone(), child.heading()));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn event(id: i64, kind: &str, role: &str, text: &str) -> Value {
        json!({ "id": id, "seq": id, "event_type": kind, "role": role, "content": text, "timestamp": format!("2026-03-01T10:00:{:02}Z", id % 60) })
    }

    fn call(id: i64, call: &str, kind: &str, text: &str) -> Value {
        let mut e = event(
            id,
            kind,
            if kind == "tool_use" {
                "assistant"
            } else {
                "tool"
            },
            text,
        );
        e["tool_call_id"] = call.into();
        e["tool_name"] = "Bash".into();
        e
    }

    fn part(events: Vec<Value>, later: Vec<Value>) -> Part {
        serde_json::from_value(json!({ "session": { "id": "s" }, "cwd": "/w", "event_total": events.len(), "events": events, "later_results": later })).unwrap()
    }

    #[test]
    fn calls_get_their_results_and_batches() {
        let p = part(
            vec![
                event(1, "message", "user", "Run them"),
                call(2, "a", "tool_use", r#"{"command":"ls"}"#),
                call(3, "b", "tool_use", r#"{"command":"pwd"}"#),
                call(4, "b", "tool_result", "/w"),
                call(5, "a", "tool_result", "src"),
                event(6, "message", "assistant", "Done"),
            ],
            vec![],
        );
        assert_eq!(
            p.items.iter().map(|i| i.key.as_str()).collect::<Vec<_>>(),
            ["e1", "c2", "c3", "e6"]
        );
        let (a, b) = (p.items[1].call().unwrap(), p.items[2].call().unwrap());
        assert_eq!(
            (a.together, a.first, a.last, a.took.as_str()),
            (2, true, false, "3.0 s")
        );
        assert_eq!((&*a.result.as_ref().unwrap().text, b.last), ("src", true));
        assert!(p.items[1].covers(5) && !p.waits);
    }

    #[test]
    fn a_cut_call_shows_the_file_that_the_answer_names() {
        let mut edit = call(1, "a", "tool_use", r#"{"old_string":"long and cu"#);
        edit["tool_name"] = "Edit".into();
        edit["is_cut"] = true.into();
        let shown = |edit: &Value| {
            let p = part(vec![edit.clone()], vec![]);
            p.items[0].call().unwrap().text.clone()
        };
        assert_eq!(shown(&edit), "");
        edit["target_path"] = "/w/src/main.rs".into();
        assert_eq!(shown(&edit), "src/main.rs");
    }

    #[test]
    fn a_result_of_a_later_part_is_claimed_once() {
        let first = part(
            vec![call(1, "a", "tool_use", "{}")],
            vec![call(9, "a", "tool_result", "late")],
        );
        assert_eq!(first.claimed, HashSet::from([9]));
        let alone = part(vec![call(9, "a", "tool_result", "late")], vec![]);
        assert_eq!(alone.items[0].call().unwrap().text, "late");
    }

    #[test]
    fn an_id_that_is_used_again_takes_the_next_result() {
        let p = part(
            vec![
                call(1, "a", "tool_use", "{}"),
                call(2, "a", "tool_result", "one"),
                call(3, "a", "tool_use", "{}"),
                call(4, "a", "tool_result", "two"),
            ],
            vec![],
        );
        let texts: Vec<_> = p
            .items
            .iter()
            .map(|i| i.call().unwrap().result.as_ref().unwrap().text.to_string())
            .collect();
        assert_eq!(texts, ["one", "two"]);
    }

    #[test]
    fn text_of_the_agent_is_apart_from_the_request() {
        let split = |t: &str| split_context(t);
        assert_eq!(
            split("<system-reminder>be kind</system-reminder>\nFix it"),
            (
                "<system-reminder>be kind</system-reminder>".into(),
                "Fix it".into()
            )
        );
        assert_eq!(
            split("<user_query>Fix it</user_query> extra"),
            ("extra".into(), "Fix it".into())
        );
        assert_eq!(
            split("<div>kept</div>"),
            (String::new(), "<div>kept</div>".into())
        );
        assert_eq!(
            split("<env-info>cut here"),
            ("<env-info>cut here".into(), String::new())
        );
        assert!(has_whole_request(
            "<user_request>a</user_request><rest-of-it>"
        ));
        let p = part(
            vec![event(1, "message", "user", "<a-b>x</a-b>Fix it")],
            vec![],
        );
        assert_eq!(
            p.items.iter().map(|i| i.key.as_str()).collect::<Vec<_>>(),
            ["x1", "e1"]
        );
    }

    #[test]
    fn a_subagent_shows_at_the_call_that_started_it() {
        let detail = |children: Value| -> Part {
            let mut spawn = call(1, "a", "tool_use", r#"{"prompt":"look, agent abcdef12"}"#);
            spawn["tool_name"] = "Task".into();
            serde_json::from_value(
                json!({ "session": { "id": "s" }, "children": children, "events": [spawn] }),
            )
            .unwrap()
        };
        let named = detail(json!([{ "id": "claude:agent-abcdef12", "title": "Look" }]));
        assert_eq!(
            named.items[0].call().unwrap().children,
            [("claude:agent-abcdef12".to_string(), "Look".to_string())]
        );
        let timed = detail(
            json!([{ "id": "claude:zzzzzz99", "title": "Look", "started_at": "2026-03-01T10:00:20Z" }]),
        );
        assert_eq!(timed.items[0].call().unwrap().children.len(), 1);
        let thread = detail(json!([{ "id": "claude:agent-abcdef12", "parent_kind": "thread" }]));
        assert!(thread.items[0].call().unwrap().children.is_empty());
    }

    #[test]
    fn a_long_message_has_a_start_and_the_same_event_the_same_hash() {
        let long = "é".repeat(3000);
        let one = part(vec![event(1, "message", "assistant", &long)], vec![]);
        let Kind::Message(m) = &one.items[0].kind else {
            panic!("a message")
        };
        assert_eq!(m.short.as_ref().unwrap().chars().count(), LONG + 2);
        let mut again = event(1, "message", "assistant", &long);
        again["id"] = 77.into();
        assert_eq!(part(vec![again], vec![]).items[0].hash, one.items[0].hash);
    }

    #[test]
    fn times_are_short() {
        let d = |s: f64| duration(Some((s * 1000.0) as i64));
        assert_eq!(
            [
                d(0.0),
                d(4.24),
                d(42.0),
                d(67.0),
                d(660.0),
                d(7260.0),
                d(200_000.0)
            ]
            .join("|"),
            "|4.2 s|42 s|1 min 7 s|11 min|2 h 1 min|2 days"
        );
    }
}
