//! Search in the open session. It runs away from the UI thread, over the
//! texts that the page has.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use px_ui::App;
use rune::{TextEdit, Tx};

use crate::events::{Item, Kind};
use crate::state::{self, Full, get, get_mut};

#[derive(Default)]
pub struct Find {
    pub edit: TextEdit,
    /// What `hits` are of, in lower case. Empty: no search.
    pub query: Rc<str>,
    /// Keys of rows, in their order.
    pub hits: Rc<Vec<String>>,
    pub at: usize,
    run: u64,
}

impl Find {
    pub fn current(&self) -> Option<&str> {
        self.hits.get(self.at).map(String::as_str)
    }
}

fn texts(item: &Item) -> Vec<&str> {
    match &item.kind {
        Kind::Message(m) => vec![&m.text],
        Kind::Note(n) => vec![&n.label, &n.text],
        Kind::Call(c) => {
            let mut all: Vec<&str> = vec![&c.name, &c.text];
            all.extend([&c.call, &c.result].into_iter().flatten().map(|b| &*b.text));
            all
        }
    }
}

/// Where `query` (in lower case) is in `text`, without regard to case.
pub fn matches(text: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_empty() {
        return Vec::new();
    }
    let lower = text.to_lowercase();
    // A few letters change their length in lower case. Then only exact ones count.
    let hay = if lower.len() == text.len() {
        &lower
    } else {
        text
    };
    hay.match_indices(query)
        .map(|(at, found)| at..at + found.len())
        .filter(|r| text.is_char_boundary(r.start) && text.is_char_boundary(r.end))
        .collect()
}

fn hits(items: &[Arc<Item>], full: &HashMap<String, Vec<Arc<str>>>, query: &str) -> Vec<String> {
    let has = |text: &str| !matches(text, query).is_empty();
    let found = |i: &Arc<Item>| {
        texts(i).into_iter().any(has)
            || full
                .get(&i.key)
                .is_some_and(|all| all.iter().any(|t| has(t)))
    };
    if query.is_empty() {
        Vec::new()
    } else {
        items
            .iter()
            .filter(|i| found(i))
            .map(|i| i.key.clone())
            .collect()
    }
}

/// The text of the search field changed. The search waits for a pause.
pub fn changed(app: &mut App, id: &str) {
    let Some(t) = get_mut(app, id) else { return };
    t.find.run += 1;
    let (run, own) = (t.find.run, id.to_string());
    app.api.later(Duration::from_millis(120), move |app, _| {
        let Some(t) = get(app, &own).filter(|t| t.find.run == run) else {
            return;
        };
        let (query, items) = (t.find.edit.text.trim().to_lowercase(), t.items.clone());
        let texts = |(key, full): (&String, &[Full; 2])| -> (String, Vec<Arc<str>>) {
            let known = full.iter().flatten().map(|(_, text)| Arc::clone(text));
            (key.clone(), known.collect())
        };
        let full: HashMap<String, Vec<Arc<str>>> = t.full.iter().map(texts).collect();
        app.api.spawn(
            move || {
                let hits = hits(&items, &full, &query);
                (query, hits)
            },
            move |app, tx, (query, hits)| {
                let Some(t) = get_mut(app, &own).filter(|t| t.find.run == run) else {
                    return;
                };
                // The first hit at or below what the reader sees.
                let first = t.first_row.get().saturating_sub(1);
                let places: HashMap<&str, usize> = hits
                    .iter()
                    .enumerate()
                    .map(|(at, key)| (key.as_str(), at))
                    .collect();
                let next = t
                    .items
                    .iter()
                    .skip(first)
                    .find_map(|i| places.get(i.key.as_str()).copied());
                t.find.at = next.unwrap_or(0);
                t.find.query = query.into();
                t.find.hits = Rc::new(hits);
                show_hit(app, &own, tx);
            },
        );
    });
}

pub fn next(app: &mut App, id: &str, forward: bool, tx: &mut Tx) {
    let Some(t) = get_mut(app, id) else { return };
    let count = t.find.hits.len();
    if count == 0 {
        return;
    }
    t.find.at = (t.find.at + if forward { 1 } else { count - 1 }) % count;
    show_hit(app, id, tx);
}

fn show_hit(app: &mut App, id: &str, tx: &mut Tx) {
    let Some(t) = get(app, id) else { return };
    let Some(key) = t.find.current().map(String::from) else {
        return;
    };
    let hidden = !t.opened.contains_key(&key)
        && t.item(&key)
            .is_some_and(|i| matches(&shown(i), &t.find.query).is_empty());
    if hidden {
        state::show(app, id, &key);
    }
    tx.scroll_center_unless_visible_in_instant("transcript", key);
}

/// The text of a closed row.
fn shown(item: &Item) -> String {
    match &item.kind {
        Kind::Message(m) => m.short.as_ref().unwrap_or(&m.text).to_string(),
        Kind::Note(n) => n.label.clone(),
        Kind::Call(c) => format!(
            "{} {}",
            if c.kind.is_empty() { &c.name } else { c.kind },
            c.text
        ),
    }
}

pub fn clear(app: &mut App, id: &str) {
    if let Some(t) = get_mut(app, id) {
        let run = t.find.run + 1;
        t.find = Find {
            run,
            ..Find::default()
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::Part;
    use serde_json::json;

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn a_search_finds_text_in_messages_and_in_closed_calls() {
        let p: Part = serde_json::from_value(json!({ "events": [
            { "id": 1, "seq": 1, "event_type": "message", "role": "user", "content": "Fix the Parser" },
            { "id": 2, "seq": 2, "event_type": "tool_use", "tool_name": "Bash", "tool_call_id": "a", "content": "{\"command\":\"ls\"}" },
            { "id": 3, "seq": 3, "event_type": "tool_result", "tool_call_id": "a", "content": "parser.rs" },
        ] })).unwrap();
        let none = HashMap::new();
        assert_eq!(hits(&p.items, &none, "parser"), ["e1", "c2"]);
        assert!(hits(&p.items, &none, "").is_empty());
        let full = HashMap::from([("c2".to_string(), vec![Arc::from("far below")])]);
        assert_eq!(hits(&p.items, &full, "far below"), ["c2"]);
        assert_eq!(matches("ÄB ab", "äb"), [0..3]);
    }
}
