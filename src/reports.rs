//! Reports that read the whole history. They need much memory, so only one
//! runs at a time, and only when a page asks for it. While a new one is made,
//! the page shows the last result.

use std::cell::Cell;
use std::sync::{Arc, LazyLock};

use anyhow::{bail, Result};
use axum::http::{HeaderValue, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;
use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;
use serde_json::Value;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::insights::data_fingerprint;
use crate::server::{run_ranged, AppState};

static ONE_AT_A_TIME: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(1)));

/// Results to keep. Each range and filter of a page has its own.
const KEEP: usize = 60;

/// Tells the page that newer data exists. It asks again with `fresh=1`.
const OLDER: &str = "x-palinex-older";

/// How a report gets its result.
pub struct Maker {
    build: bool,
    store: bool,
    older: Cell<bool>,
    missing: Cell<bool>,
}

impl Maker {
    /// The stored result while the data stays the same. Otherwise `make` runs,
    /// or the last result is used when this is only a quick look.
    pub fn report<T: Serialize>(
        &self,
        conn: &Connection,
        key: &str,
        make: impl FnOnce() -> Result<T>,
    ) -> Result<Value> {
        if !self.store {
            return Ok(serde_json::to_value(make()?)?);
        }
        let key = format!("report:{key}");
        let version = format!("{}|", env!("CARGO_PKG_VERSION"));
        // Ranges such as "7 days" end today.
        let today = chrono::Utc::now().date_naive();
        let current = format!("{version}{today}|{}", data_fingerprint(conn)?);
        let stored: Option<(String, String)> = conn
            .query_row(
                "SELECT fingerprint, payload FROM prepared_facts WHERE key = ?1",
                [&key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .unwrap_or(None);
        if let Some((fingerprint, payload)) = stored {
            let is_current = fingerprint == current;
            if is_current || (!self.build && fingerprint.starts_with(&version)) {
                if let Ok(value) = serde_json::from_str(&payload) {
                    self.older.set(!is_current);
                    return Ok(value);
                }
            }
        }
        if !self.build {
            self.missing.set(true);
            bail!("There is no result yet.");
        }
        let value = serde_json::to_value(make()?)?;
        let _ = conn.execute(
            "INSERT OR REPLACE INTO prepared_facts (key, fingerprint, payload)
             VALUES (?1, ?2, ?3)",
            params![key, current, value.to_string()],
        );
        let _ = conn.execute(
            "DELETE FROM prepared_facts WHERE key LIKE 'report:%' AND rowid NOT IN (
                 SELECT rowid FROM prepared_facts WHERE key LIKE 'report:%'
                 ORDER BY rowid DESC LIMIT ?1)",
            [KEEP],
        );
        Ok(value)
    }
}

/// The key of a request, and how it wants the report: `fresh=1` asks for a new
/// one, `last=1` for the last one or `null`.
fn key(uri: &Uri) -> (String, bool, bool) {
    let parts: Vec<&str> = uri.query().unwrap_or_default().split('&').collect();
    let has = |part: &str| parts.contains(&part);
    let (fresh, last) = (has("fresh=1"), has("last=1"));
    let of_report = |part: &&str| !["fresh=1", "last=1"].contains(part);
    let query: Vec<&str> = parts.iter().copied().filter(of_report).collect();
    (format!("{}?{}", uri.path(), query.join("&")), fresh, last)
}

/// Answer with the last result at once, or make a new one when it is this
/// report's turn. A page that was closed gives up its place in the row.
pub async fn respond<F>(
    state: &AppState,
    uri: &Uri,
    range_kind: &str,
    work: F,
) -> Result<Response, String>
where
    F: Fn(&Connection, &Maker, &str) -> Result<Value> + Send + Sync + 'static,
{
    let (key, fresh, last) = key(uri);
    // The past 24 hours move all the time, so no result stays correct.
    let store = range_kind != "24h";
    let work = Arc::new(work);
    // The turn ends with the work, also when the page is closed before that.
    let run = |turn: Option<OwnedSemaphorePermit>| {
        let (work, key) = (work.clone(), key.clone());
        run_ranged(state.db.clone(), range_kind, move |conn| {
            let maker = Maker {
                build: turn.is_some(),
                store,
                older: Cell::new(false),
                missing: Cell::new(false),
            };
            let result = work(conn, &maker, &key);
            drop(turn);
            match result {
                Ok(value) => Ok(Some((value, maker.older.get()))),
                Err(_) if maker.missing.get() => Ok(None),
                Err(e) => Err(e),
            }
        })
    };
    if store && !fresh {
        if let Some((value, older)) = run(None).await? {
            let mut response = Json(value).into_response();
            if older {
                let headers = response.headers_mut();
                headers.insert(OLDER, HeaderValue::from_static("1"));
            }
            return Ok(response);
        }
        if last {
            return Ok(Json(Value::Null).into_response());
        }
    }
    let turn = ONE_AT_A_TIME.clone().acquire_owned().await;
    let result = run(Some(turn.map_err(|e| e.to_string())?)).await;
    state.writer.tidy();
    match result? {
        Some((value, _)) => Ok(Json(value).into_response()),
        None => Err("The report could not be made.".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_result_stays_until_a_new_one_is_made() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../migrations/001_initial.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../migrations/014_prepared_facts.sql"))
            .unwrap();
        let ask = |build: bool, store: bool, value: i64| {
            let maker = Maker {
                build,
                store,
                older: Cell::new(false),
                missing: Cell::new(false),
            };
            let result = maker.report(&conn, "k", || Ok(value)).ok();
            (result.and_then(|v| v.as_i64()), maker.older.get())
        };
        assert_eq!(ask(false, true, 1), (None, false));
        assert_eq!(ask(true, true, 1), (Some(1), false));
        assert_eq!(ask(true, true, 2), (Some(1), false), "the data is the same");
        crate::adapters::data_changed(&conn).unwrap();
        assert_eq!(ask(false, true, 2), (Some(1), true));
        assert_eq!(ask(true, true, 2), (Some(2), false));
        assert_eq!(ask(false, true, 3), (Some(2), false));
        assert_eq!(ask(true, false, 4), (Some(4), false), "never stored");
        assert_eq!(ask(false, true, 5), (Some(2), false));
    }

    #[test]
    fn the_key_leaves_out_how_the_page_asks() {
        let of = |uri: &'static str| key(&Uri::from_static(uri));
        assert_eq!(of("/a?x=1&fresh=1"), ("/a?x=1".to_string(), true, false));
        assert_eq!(of("/a?x=1&last=1"), ("/a?x=1".to_string(), false, true));
        assert_eq!(of("/a?x=1"), ("/a?x=1".to_string(), false, false));
        assert_eq!(of("/a?fresh=1").0, of("/a").0);
    }
}
