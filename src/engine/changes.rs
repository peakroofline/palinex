//! Which sessions changed, so an open page can add new messages.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;
use tokio::sync::watch;

/// Changes to remember. A page that is further behind loads everything again.
const MAX_CHANGES: usize = 500;

pub struct Changes {
    /// Each number names a moment. It only grows, also after a restart.
    number: watch::Sender<i64>,
    /// `None` stands for a change that is not limited to one session.
    recent: Mutex<VecDeque<(i64, Option<String>)>>,
    first: i64,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Since {
    pub number: i64,
    pub changed: bool,
    /// `null` when any session can have changed.
    pub sessions: Option<Vec<String>>,
}

impl Default for Changes {
    fn default() -> Self {
        let first = chrono::Utc::now().timestamp_millis();
        Self {
            number: watch::Sender::new(first),
            recent: Mutex::default(),
            first,
        }
    }
}

impl Changes {
    pub fn add(&self, sessions: Vec<String>) {
        self.push(sessions.into_iter().map(Some).collect());
    }

    pub fn add_everything(&self) {
        self.push(vec![None]);
    }

    fn push(&self, changes: Vec<Option<String>>) {
        if changes.is_empty() {
            return;
        }
        let mut recent = self.recent.lock().unwrap();
        let number = *self.number.borrow() + 1;
        recent.extend(changes.into_iter().map(|change| (number, change)));
        let extra = recent.len().saturating_sub(MAX_CHANGES);
        recent.drain(..extra);
        self.number.send_replace(number);
    }

    pub fn since(&self, known: i64) -> Since {
        let recent = self.recent.lock().unwrap();
        let number = *self.number.borrow();
        let oldest = match recent.front() {
            Some((oldest, _)) if recent.len() == MAX_CHANGES => *oldest,
            _ => self.first,
        };
        let new = recent.iter().filter(|(n, _)| *n > known);
        let mut sessions: Option<Vec<String>> = new.map(|(_, session)| session.clone()).collect();
        if known < oldest || known > number {
            sessions = None;
        }
        if let Some(sessions) = &mut sessions {
            sessions.sort();
            sessions.dedup();
        }
        Since {
            number,
            changed: number != known,
            sessions,
        }
    }

    /// Wait until something changed after `known`, but not longer than `limit`.
    pub async fn wait(&self, known: i64, limit: Duration) -> Since {
        let mut number = self.number.subscribe();
        let _ = tokio::time::timeout(limit, number.wait_for(|n| *n != known)).await;
        self.since(known)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_sessions_that_changed() {
        let changes = Changes::default();
        let start = changes.since(0).number;
        assert!(!changes.since(start).changed);
        changes.add(vec!["b".into(), "a".into()]);
        changes.add(vec!["a".into()]);
        let since = changes.since(start);
        assert!(since.changed);
        assert_eq!(since.sessions, Some(vec!["a".into(), "b".into()]));
        assert_eq!(changes.since(start + 1).sessions, Some(vec!["a".into()]));
        // A page from before a restart, or too far behind, knows nothing.
        assert_eq!(changes.since(start - 1).sessions, None);
        changes.add((0..MAX_CHANGES).map(|n| n.to_string()).collect());
        assert_eq!(changes.since(start).sessions, None);
        changes.add_everything();
        assert_eq!(changes.since(changes.since(0).number - 1).sessions, None);
    }
}
