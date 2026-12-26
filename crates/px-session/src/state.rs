//! The open transcripts and how their events arrive: a first small part at
//! once, the rest in parts of a thousand, later only what is new.

use std::cell::Cell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use px_ui::route::SessionJump;
use px_ui::{ApiError, App};
use rune::{LiveText, Tx};

use crate::calls::{self, Input, Sign};
use crate::events::{Body, Facts, Item, Kind, Part};
use crate::find::Find;
use crate::{list, raven};

const FIRST: i64 = 300;
const PART: i64 = 1000;
/// Sessions that stay in memory, so that going back is instant.
const KEPT: usize = 4;
/// A text with more lines or bytes than this is drawn line by line.
const BIG_LINES: usize = 300;
const BIG_BYTES: usize = 40_000;

#[derive(Default)]
pub struct State {
    /// The most recent is the last.
    open: Vec<Transcript>,
    pub list: list::List,
}

impl State {
    pub fn transcript(&self, id: &str) -> Option<&Transcript> {
        self.open.iter().find(|t| t.id == id)
    }
    pub fn transcript_mut(&mut self, id: &str) -> Option<&mut Transcript> {
        self.open.iter_mut().find(|t| t.id == id)
    }
}

pub fn get<'a>(app: &'a App, id: &str) -> Option<&'a Transcript> {
    app.slot::<State>()?.transcript(id)
}
pub fn get_mut<'a>(app: &'a mut App, id: &str) -> Option<&'a mut Transcript> {
    app.slot_mut::<State>().transcript_mut(id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Input,
    Result,
}

/// A text of an opened call, ready to draw.
pub struct Pane {
    pub text: String,
    /// In order and apart from each other.
    pub marks: Vec<(Range<usize>, Mark)>,
    /// Only for a big text.
    pub lines: Vec<Range<usize>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Add,
    Del,
    Gap,
    Name,
}

impl Pane {
    fn sealed(text: String, marks: Vec<(Range<usize>, Mark)>) -> Rc<Self> {
        let big = text.len() > BIG_BYTES
            || text.bytes().filter(|b| *b == b'\n').take(BIG_LINES).count() == BIG_LINES;
        let mut lines = Vec::new();
        if big {
            let mut at = 0;
            for line in text.split('\n') {
                lines.push(at..at + line.len());
                at += line.len() + 1;
            }
        }
        Rc::new(Self { text, marks, lines })
    }

    pub fn plain(text: &str) -> Rc<Self> {
        let clean = if text.contains('\r') {
            text.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            text.to_string()
        };
        Self::sealed(
            if clean.is_empty() {
                "(empty)".into()
            } else {
                clean
            },
            Vec::new(),
        )
    }

    pub fn of(input: Input) -> Rc<Self> {
        let (mut text, mut marks) = (String::new(), Vec::new());
        match input {
            Input::Text(plain) => return Self::plain(&plain),
            Input::Diff(rows) => {
                for (sign, line) in rows {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    let from = text.len();
                    let (first, mark) = match sign {
                        Sign::Add => ("+ ", Some(Mark::Add)),
                        Sign::Del => ("- ", Some(Mark::Del)),
                        Sign::Gap => ("", Some(Mark::Gap)),
                        Sign::Same => ("  ", None),
                    };
                    text.push_str(first);
                    text.push_str(&line);
                    if let Some(mark) = mark {
                        marks.push((from..text.len(), mark));
                    }
                }
            }
            Input::Fields(fields) => {
                for (name, value) in fields {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    marks.push((text.len()..text.len() + name.len(), Mark::Name));
                    text.push_str(&name);
                    text.push(' ');
                    text.push_str(&value);
                }
            }
        }
        Self::sealed(text, marks)
    }

    /// The mark of the line that starts at `start`.
    pub fn mark_at(&self, start: usize) -> Option<&(Range<usize>, Mark)> {
        self.marks
            .binary_search_by_key(&start, |(r, _)| r.start)
            .ok()
            .map(|at| &self.marks[at])
    }
}

#[derive(Default)]
pub struct Panes {
    pub input: Option<Rc<Pane>>,
    pub result: Option<Rc<Pane>>,
}

struct Loaded {
    offset: i64,
    first_item: usize,
    waits: bool,
}

/// Parts on their way.
struct Load {
    /// Where the next part to show starts.
    next: i64,
    until: i64,
    early: BTreeMap<i64, Part>,
    /// Show the parts when all are here, because they replace rows on screen.
    replace: bool,
}

pub struct Transcript {
    pub id: String,
    pub facts: Rc<Facts>,
    pub items: Arc<Vec<Arc<Item>>>,
    /// Grows when `items` changes.
    pub version: u64,
    pub error: Option<ApiError>,
    parts: Vec<Loaded>,
    claimed: HashSet<i64>,
    /// Events that `items` show.
    loaded: i64,
    first_event: Option<i64>,
    load: Option<Load>,
    /// The answer that `grow` saw last.
    head: Option<Rc<Part>>,
    pub opened: HashMap<String, Panes>,
    pub raw: HashSet<String>,
    /// Complete texts, with the length they were loaded for.
    pub full: HashMap<(String, Side), (Option<i64>, Arc<str>)>,
    pub busy: HashSet<(String, Side)>,
    /// Files of edits whose arguments are cut before the name.
    pub names: HashMap<String, String>,
    pub find: Find,
    /// The row that a link leads to.
    pub marked: Option<String>,
    jump: Option<Jump>,
    /// The reader is at the end, so new events stay in view.
    pub follow: bool,
    /// Which events are in view. It changes while scrolling without a new view.
    pub range: LiveText,
    pub first_row: Cell<usize>,
    pub children_open: bool,
    pub raven: raven::Panel,
}

#[derive(Clone, Copy)]
enum Jump {
    Event(i64),
    End,
}

impl Transcript {
    fn new(id: String) -> Self {
        Self {
            id,
            facts: Rc::default(),
            items: Arc::default(),
            version: 0,
            error: None,
            parts: Vec::new(),
            claimed: HashSet::new(),
            loaded: 0,
            first_event: None,
            load: None,
            head: None,
            opened: HashMap::new(),
            raw: HashSet::new(),
            full: HashMap::new(),
            busy: HashSet::new(),
            names: HashMap::new(),
            find: Find::default(),
            marked: None,
            jump: None,
            follow: false,
            range: LiveText::new(""),
            first_row: Cell::new(0),
            children_open: false,
            raven: raven::Panel::default(),
        }
    }

    pub fn is_ready(&self) -> bool {
        self.version > 0
    }
    pub fn loading_more(&self) -> bool {
        self.version > 0 && self.load.is_some()
    }
    pub fn item(&self, key: &str) -> Option<&Arc<Item>> {
        self.items.iter().find(|i| i.key == key)
    }

    pub fn full(&self, key: &str, side: Side, body: &Body) -> Option<&Arc<str>> {
        self.full
            .get(&(key.to_string(), side))
            .filter(|(len, _)| *len == body.full_len)
            .map(|(_, text)| text)
    }

    /// The text of an event: the start of it, or all of it after a load.
    pub fn text(&self, key: &str, side: Side, body: &Body) -> Arc<str> {
        self.full(key, side, body).unwrap_or(&body.text).clone()
    }

    pub fn is_partial(&self, key: &str, side: Side, body: &Body) -> bool {
        body.cut && self.full(key, side, body).is_none()
    }

    /// Build the texts of an opened row again.
    fn open_panes(&mut self, key: &str) {
        let Some(item) = self.item(key).cloned() else {
            return;
        };
        let panes = match &item.kind {
            Kind::Call(call) => {
                let input = call.call.as_ref().map(|b| {
                    let text = self.text(key, Side::Input, b);
                    if self.raw.contains(key) {
                        Pane::plain(&text)
                    } else {
                        Pane::of(calls::input(&call.name, &text))
                    }
                });
                Panes {
                    input,
                    result: call
                        .result
                        .as_ref()
                        .map(|b| Pane::plain(&self.text(key, Side::Result, b))),
                }
            }
            _ => Panes::default(),
        };
        self.opened.insert(key.to_string(), panes);
    }

    fn append(&mut self, part: Part) {
        let first_item = self.items.len();
        let shown_before = |i: &Arc<Item>| {
            i.call().is_some_and(|c| {
                c.call.is_none()
                    && c.result
                        .as_ref()
                        .is_some_and(|r| self.claimed.contains(&r.event))
            })
        };
        let new: Vec<_> = part
            .items
            .into_iter()
            .filter(|i| !shown_before(i))
            .collect();
        Arc::make_mut(&mut self.items).extend(new);
        self.parts.push(Loaded {
            offset: part.offset,
            first_item,
            waits: part.waits,
        });
        self.claimed.extend(part.claimed);
        self.loaded = part.offset + part.count;
        if part.offset == 0 {
            self.first_event = part.first_event;
        }
        self.version += 1;
    }

    fn cut_from(&mut self, offset: i64) {
        let at = self
            .parts
            .iter()
            .position(|p| p.offset >= offset)
            .unwrap_or(self.parts.len());
        if let Some(p) = self.parts.get(at) {
            Arc::make_mut(&mut self.items).truncate(p.first_item);
        }
        self.parts.truncate(at);
    }

    /// Take a part that arrived. True when all of a load is on screen.
    fn take(&mut self, part: Part) -> bool {
        let Some(mut load) = self.load.take() else {
            return false;
        };
        load.until = part.facts.event_total;
        load.early.insert(part.offset, part);
        let here: i64 = load.early.values().map(|p| p.count).sum();
        if load.replace && load.next + here < load.until {
            self.load = Some(load);
            return false;
        }
        if load.replace {
            self.cut_from(load.next);
        }
        while let Some(part) = load.early.remove(&load.next) {
            // An empty part would come again and again.
            if part.count == 0 {
                load.until = load.next;
            }
            load.next += part.count;
            let empty = part.count == 0;
            self.append(part);
            if empty {
                break;
            }
        }
        if load.next < load.until {
            self.load = Some(load);
            return false;
        }
        let keys: Vec<String> = self.opened.keys().cloned().collect();
        for key in keys {
            self.open_panes(&key);
        }
        true
    }

    /// The row that shows an event, or the one before it.
    fn row_of(&self, seq: i64) -> Option<&Arc<Item>> {
        self.items
            .iter()
            .find(|i| i.covers(seq))
            .or_else(|| self.items.iter().rev().find(|i| i.seq <= seq))
            .or(self.items.first())
    }

    /// Rows of the list in view: the first and the last row are not events.
    pub fn show_range(&self, rows: Range<usize>) {
        self.first_row.set(rows.start);
        self.range.set(self.range_text(&rows));
    }

    /// "3–40 of 5,000"
    pub fn range_text(&self, rows: &Range<usize>) -> String {
        let Some(last) = self.items.len().checked_sub(1) else {
            return String::new();
        };
        let (first, end) = (
            &self.items[rows.start.saturating_sub(1).min(last)],
            &self.items[rows.end.saturating_sub(2).min(last)],
        );
        let (from, total) = (
            self.items[0].seq.min(1),
            self.facts.event_total.max(self.loaded),
        );
        let end = end.call().map_or(end.seq, |c| c.result_seq.max(end.seq));
        let number = |n: i64| px_ui::fmt::number(n.clamp(1, total.max(1)) as f64);
        format!(
            "{}–{} of {}",
            number(first.seq - from + 1),
            number(end - from + 1),
            number(total)
        )
    }
}

fn path(id: &str) -> String {
    format!("/api/sessions/{}", px_ui::api::encode(id))
}

/// A small query that says when the session grew.
pub fn head_path(id: &str) -> String {
    path(id) + "?limit=1&offset=0"
}

/// Make the session the open one, load it once and follow a link to an event.
pub fn open(app: &mut App, id: &str, tx: &mut Tx) {
    let jump = app.slot::<SessionJump>().and_then(|j| j.0);
    if jump.is_some() {
        app.slot_mut::<SessionJump>().0 = None;
    }
    let state = app.slot_mut::<State>();
    let known = state.open.iter().position(|t| t.id == id);
    let mut t = match known {
        Some(at) => state.open.remove(at),
        None => Transcript::new(id.into()),
    };
    if let Some(seq) = jump {
        t.jump = Some(Jump::Event(seq));
    }
    state.open.push(t);
    let extra = state.open.len().saturating_sub(KEPT);
    state.open.drain(..extra);
    if known.is_none() {
        load_first(app, id)
    } else {
        go_to_jump(app, id, tx)
    }
}

pub fn load_first(app: &mut App, id: &str) {
    let Some(t) = get_mut(app, id) else { return };
    t.error = None;
    t.load = Some(Load {
        next: 0,
        until: 0,
        early: BTreeMap::new(),
        replace: false,
    });
    fetch(app, id, 0, FIRST);
}

fn fetch(app: &App, id: &str, offset: i64, limit: i64) {
    let own = id.to_string();
    app.api.get::<Part>(
        format!("{}?limit={limit}&offset={offset}", path(id)),
        move |app, tx, answer| landed(app, &own, answer, tx),
    );
}

fn landed(app: &mut App, id: &str, answer: Result<Part, ApiError>, tx: &mut Tx) {
    let Some(t) = get_mut(app, id) else { return };
    let part = match answer {
        Ok(part) => part,
        Err(error) => {
            t.load = None;
            // What is on screen stays. The next change loads the rest.
            if t.is_ready() {
                app.toast(
                    format!("Could not load all events: {}", error.message),
                    true,
                    tx,
                )
            } else {
                t.error = Some(error)
            }
            return;
        }
    };
    let first = !t.is_ready();
    if first {
        t.facts = Rc::new(part.facts.clone());
    }
    let (count, total) = (part.count, part.facts.event_total);
    let done = t.take(part);
    if first && !done {
        // The other parts, all at once.
        for at in (count..total).step_by(PART as usize) {
            fetch(app, id, at, PART);
        }
    }
    if first || done {
        go_to_jump(app, id, tx);
        name_files(app, id);
    }
    if done {
        grow(app, id);
    }
}

/// The view saw a new answer of `head_path`.
pub fn needs_grow(t: &Transcript, head: &Rc<Part>) -> bool {
    t.is_ready() && t.load.is_none() && !t.head.as_ref().is_some_and(|h| Rc::ptr_eq(h, head))
}

/// The session changed: load the events that are new.
pub fn grow(app: &mut App, id: &str) {
    let Some(head) = app.query::<Part>(&head_path(id)).data else {
        return;
    };
    let Some(t) = get_mut(app, id).filter(|t| needs_grow(t, &head)) else {
        return;
    };
    t.facts = Rc::new(head.facts.clone());
    t.head = Some(head.clone());
    let total = head.facts.event_total;
    let same = head.first_event == t.first_event;
    if same && total == t.loaded {
        return;
    }
    // A small log is stored again in full, with new ids.
    let from = if !same || total < t.loaded {
        0
    } else {
        let last = t.parts.len().saturating_sub(1);
        // The part before can hold a call that waits for its result.
        let at = if last > 0 && t.parts[last - 1].waits {
            last - 1
        } else {
            last
        };
        t.parts.get(at).map_or(0, |p| p.offset)
    };
    t.load = Some(Load {
        next: from,
        until: total,
        early: BTreeMap::new(),
        replace: true,
    });
    if from == 0 {
        t.claimed.clear();
    }
    for at in (from..total.max(from + 1)).step_by(PART as usize) {
        fetch(app, id, at, PART);
    }
}

fn go_to_jump(app: &mut App, id: &str, tx: &mut Tx) {
    let Some(t) = get_mut(app, id) else { return };
    match t.jump {
        Some(Jump::End) if t.load.is_none() => {
            t.jump = None;
            tx.scroll_to_bottom_instant("transcript");
        }
        Some(Jump::Event(seq)) if t.is_ready() && (seq < t.loaded || t.load.is_none()) => {
            t.jump = None;
            let Some(key) = t.row_of(seq).map(|i| i.key.clone()) else {
                return;
            };
            t.marked = Some(key.clone());
            tx.scroll_center_in_instant("transcript", key);
        }
        _ => {}
    }
}

pub fn to_end(app: &mut App, id: &str, tx: &mut Tx) {
    let Some(t) = get_mut(app, id) else { return };
    if t.load.is_some() {
        t.jump = Some(Jump::End);
    }
    tx.scroll_to_bottom("transcript");
}

pub fn to_start(tx: &mut Tx) {
    tx.scroll_to("transcript", 0.0, 0.0);
}

/// Go to the message of the user before or after the first row in view.
pub fn to_turn(app: &mut App, id: &str, forward: bool, tx: &mut Tx) {
    let Some(t) = get_mut(app, id) else { return };
    let first = t.first_row.get();
    // Right after a jump the row it went to counts, not the one above it.
    let marked = t
        .marked
        .as_ref()
        .and_then(|k| t.items.iter().position(|i| i.key == *k))
        .map(|at| at + 1);
    let here = marked
        .filter(|at| (first..first + 4).contains(at))
        .unwrap_or(first);
    let mut turns = t
        .items
        .iter()
        .enumerate()
        .filter(|(_, i)| i.is_user_turn())
        .map(|(at, i)| (at + 1, &i.key));
    let next = if forward {
        turns.find(|(at, _)| *at > here)
    } else {
        turns.rfind(|(at, _)| *at < here)
    };
    let Some(key) = next.map(|(_, key)| key.clone()) else {
        return if forward {
            to_end(app, id, tx)
        } else {
            to_start(tx)
        };
    };
    t.marked = Some(key.clone());
    tx.scroll_key_to(key, 76.0);
}

/// Open or close a row.
pub fn toggle(app: &mut App, id: &str, key: &str, tx: &mut Tx) {
    let Some(t) = get_mut(app, id) else { return };
    if t.opened.remove(key).is_none() {
        show(app, id, key);
    }
    tx.keep_on_screen(key);
}

pub fn show(app: &mut App, id: &str, key: &str) {
    let Some(t) = get_mut(app, id) else { return };
    t.open_panes(key);
    // A diff and a message need all of their text.
    let whole = t.item(key).is_some_and(|i| match &i.kind {
        Kind::Call(c) => c.call.is_some(),
        Kind::Message(_) => true,
        Kind::Note(_) => false,
    });
    if whole {
        load_full(app, id, key, Side::Input);
    }
}

pub fn toggle_raw(app: &mut App, id: &str, key: &str) {
    let Some(t) = get_mut(app, id) else { return };
    if !t.raw.remove(key) {
        t.raw.insert(key.into());
    }
    t.open_panes(key);
}

fn body(item: &Item, side: Side) -> Option<&Body> {
    match (&item.kind, side) {
        (Kind::Message(m), _) => Some(&m.body),
        (Kind::Note(n), _) => Some(&n.body),
        (Kind::Call(c), Side::Input) => c.call.as_ref(),
        (Kind::Call(c), Side::Result) => c.result.as_ref(),
    }
}

#[derive(serde::Deserialize)]
struct FullText {
    text: String,
}

pub fn load_full(app: &mut App, id: &str, key: &str, side: Side) {
    let Some(t) = get_mut(app, id) else { return };
    let Some(b) = t.item(key).and_then(|i| body(i, side).cloned()) else {
        return;
    };
    let place = (key.to_string(), side);
    if !t.is_partial(key, side, &b) || !t.busy.insert(place.clone()) {
        return;
    }
    let own = id.to_string();
    app.api.get::<FullText>(
        format!("/api/events/{}/body", b.event),
        move |app, tx, answer| {
            let Some(t) = get_mut(app, &own) else { return };
            t.busy.remove(&place);
            match answer {
                Ok(answer) => {
                    let key = place.0.clone();
                    t.full.insert(place, (b.full_len, answer.text.into()));
                    if t.opened.contains_key(&key) {
                        t.open_panes(&key);
                    }
                }
                Err(error) => app.toast(
                    format!("Could not load the full text: {}", error.message),
                    true,
                    tx,
                ),
            }
        },
    );
}

/// The start of a long edit does not always hold the name of the file.
fn name_files(app: &mut App, id: &str) {
    let Some(t) = get(app, id) else { return };
    let cwd = t.facts.cwd.clone().unwrap_or_default();
    let wanted: Vec<_> = t
        .items
        .iter()
        .filter_map(|i| {
            let call = i
                .call()
                .filter(|c| c.no_file && !t.names.contains_key(&i.key))?;
            let body = call
                .call
                .as_ref()
                .filter(|b| b.cut && b.full_len.unwrap_or(0) < 400_000)?;
            Some((i.key.clone(), call.name.clone(), body.event))
        })
        .take(200)
        .collect();
    for (key, name, event) in wanted {
        let (own, cwd) = (id.to_string(), cwd.clone());
        app.api.get::<FullText>(
            format!("/api/events/{event}/body"),
            move |app, _, answer| {
                let (Ok(answer), Some(t)) = (answer, get_mut(app, &own)) else {
                    return;
                };
                t.names
                    .insert(key, calls::summarize(&name, &answer.text, &cwd).text);
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn part(offset: i64, count: i64, total: i64, first_id: i64) -> Part {
        let events: Vec<_> = (offset..offset + count).map(|n| json!({ "id": first_id + n, "seq": n, "event_type": "message", "role": "assistant", "content": format!("m{n}") })).collect();
        serde_json::from_value(json!({ "session": { "id": "s" }, "event_total": total, "event_offset": offset, "events": events })).unwrap()
    }

    fn load(t: &mut Transcript, next: i64, replace: bool) {
        t.load = Some(Load {
            next,
            until: 0,
            early: BTreeMap::new(),
            replace,
        });
    }

    #[test]
    fn parts_show_in_order_whatever_order_they_come_in() {
        let mut t = Transcript::new("s".into());
        load(&mut t, 0, false);
        assert!(!t.take(part(0, 3, 9, 100)));
        assert!(!t.take(part(6, 3, 9, 100)));
        assert_eq!(t.items.len(), 3);
        assert!(t.take(part(3, 3, 9, 100)));
        assert_eq!(
            t.items.iter().map(|i| i.seq).collect::<Vec<_>>(),
            (0..9).collect::<Vec<_>>()
        );
        assert_eq!(t.range_text(&(0..11)), "1–9 of 9");
    }

    #[test]
    fn a_session_that_grew_replaces_only_its_last_part() {
        let mut t = Transcript::new("s".into());
        load(&mut t, 0, false);
        t.take(part(0, 3, 5, 100));
        t.take(part(3, 2, 5, 100));
        let kept = t.items[0].clone();
        load(&mut t, 3, true);
        assert!(t.take(part(3, 4, 7, 100)));
        assert_eq!((t.items.len(), t.loaded), (7, 7));
        assert!(Arc::ptr_eq(&kept, &t.items[0]));
        assert_eq!(t.row_of(5).unwrap().key, "e5");
    }

    #[test]
    fn a_big_text_is_cut_into_lines_and_a_diff_marks_its_lines() {
        let text = vec!["line"; 500].join("\r\n");
        let pane = Pane::plain(&text);
        assert_eq!(pane.lines.len(), 500);
        assert_eq!(&pane.text[pane.lines[499].clone()], "line");
        let pane = Pane::of(Input::Diff(vec![
            (Sign::Same, "a".into()),
            (Sign::Add, "b".into()),
        ]));
        assert_eq!((pane.text.as_str(), pane.lines.len()), ("  a\n+ b", 0));
        assert_eq!(pane.mark_at(4).unwrap(), &(4..7, Mark::Add));
        assert_eq!(&*Pane::plain("").text, "(empty)");
    }
}
