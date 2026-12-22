//! Writes the events of a session. A row that did not change keeps its id, so
//! tasks, findings and notes that point to it stay correct.

use std::collections::HashMap;

use anyhow::Result;
use rusqlite::{params, Connection, OptionalExtension, Row};

use super::ParsedEvent;

/// What can change on an event without making it a different event.
#[derive(Debug, PartialEq)]
struct Details {
    timestamp: Option<String>,
    model: Option<String>,
    is_error: bool,
    tokens: [i64; 5],
    rate_model: Option<String>,
    speed: Option<String>,
    reported_cost: Option<f64>,
    cost: Option<f64>,
    full_len: Option<i64>,
    tool_call_id: Option<String>,
}

impl Details {
    /// Reads the columns of `COLUMNS` from position `at`.
    fn read(row: &Row<'_>, at: usize) -> rusqlite::Result<Self> {
        Ok(Self {
            timestamp: row.get(at)?,
            model: row.get(at + 1)?,
            is_error: row.get::<_, i64>(at + 2)? != 0,
            tokens: [
                row.get(at + 3)?,
                row.get(at + 4)?,
                row.get(at + 5)?,
                row.get(at + 6)?,
                row.get(at + 7)?,
            ],
            rate_model: row.get(at + 8)?,
            speed: row.get(at + 9)?,
            reported_cost: row.get(at + 10)?,
            cost: row.get(at + 11)?,
            full_len: row.get(at + 12)?,
            tool_call_id: row.get(at + 13)?,
        })
    }
}

const COLUMNS: &str = "timestamp, model, is_error, input_tokens, output_tokens, \
     cache_read_tokens, cache_write_tokens, cache_write_1h_tokens, rate_model, speed, \
     reported_cost_usd, cost_usd, full_len, tool_call_id";

struct Stored {
    id: i64,
    role: String,
    event_type: String,
    tool_name: Option<String>,
    content: String,
    body: Option<Vec<u8>>,
    details: Details,
}

/// An event with its preview in `event.content`.
pub struct NewEvent<'a> {
    pub event: &'a ParsedEvent,
    /// The full text, when the preview is cut.
    pub body: Option<&'a str>,
    pub full_len: i64,
    pub model: Option<&'a str>,
    pub cost: Option<f64>,
}

impl NewEvent<'_> {
    fn details(&self) -> Details {
        let e = self.event;
        let id = match e.event_type.as_str() {
            "tool_result" => &e.tool_result_for,
            _ => &e.tool_call_id,
        };
        Details {
            timestamp: e.timestamp.clone(),
            model: self.model.map(str::to_string),
            is_error: e.is_error,
            tokens: [
                e.input_tokens,
                e.output_tokens,
                e.cache_read_tokens,
                e.cache_write_tokens,
                e.cache_write_1h_tokens,
            ],
            rate_model: e.rate_model.clone(),
            speed: e.speed.clone(),
            reported_cost: e.reported_cost_usd,
            cost: self.cost,
            full_len: Some(self.full_len),
            tool_call_id: id.clone().filter(|id| !id.trim().is_empty()),
        }
    }

    fn is_same_event(&self, stored: &Stored) -> Result<bool> {
        let e = self.event;
        if e.role != stored.role
            || e.event_type != stored.event_type
            || e.tool_name != stored.tool_name
            || e.content != stored.content
        {
            return Ok(false);
        }
        Ok(match (self.body, &stored.body) {
            (Some(new), Some(old)) => {
                stored.details.full_len == Some(self.full_len) && unpack(old)? == new
            }
            // Only an older version leaves out the length and the full text.
            (_, None) => {
                stored.details.full_len.is_none() || stored.details.full_len == Some(self.full_len)
            }
            (None, Some(_)) => false,
        })
    }
}

fn unpack(body: &[u8]) -> Result<String> {
    Ok(String::from_utf8(zstd::decode_all(body)?)?)
}

/// The full text of an event.
pub fn full_text(conn: &Connection, event_id: i64) -> Result<Option<String>> {
    let row = conn.query_row(
        "SELECT e.content, b.body FROM events e
         LEFT JOIN event_bodies b ON b.event_id = e.id WHERE e.id = ?1",
        [event_id],
        |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<Vec<u8>>>(1)?,
            ))
        },
    );
    match row.optional()? {
        Some((_, Some(body))) => unpack(&body).map(Some),
        Some((content, None)) => Ok(Some(content.unwrap_or_default())),
        None => Ok(None),
    }
}

fn stored_events(conn: &Connection, session: &str, from: i64) -> Result<HashMap<i64, Stored>> {
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT seq, id, role, event_type, tool_name, COALESCE(content, ''), body, {COLUMNS}
         FROM events LEFT JOIN event_bodies ON event_id = id
         WHERE session_id = ?1 AND seq >= ?2"
    ))?;
    let rows = stmt.query_map(params![session, from], |r| {
        let stored = Stored {
            id: r.get(1)?,
            role: r.get(2)?,
            event_type: r.get(3)?,
            tool_name: r.get(4)?,
            content: r.get(5)?,
            body: r.get(6)?,
            details: Details::read(r, 7)?,
        };
        Ok((r.get(0)?, stored))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Make the stored events of a session, from `from` on, equal to `events`.
/// Returns the id of each event and whether anything was written.
pub fn write_events(
    conn: &Connection,
    session: &str,
    events: &[NewEvent<'_>],
    from: i64,
) -> Result<(Vec<i64>, bool)> {
    let mut stored = stored_events(conn, session, from)?;
    let mut kept: Vec<Option<Stored>> = Vec::with_capacity(events.len());
    for new in events {
        kept.push(match stored.remove(&new.event.seq) {
            Some(old) if new.is_same_event(&old)? => Some(old),
            Some(old) => {
                stored.insert(new.event.seq, old);
                None
            }
            None => None,
        });
    }
    let mut wrote = !stored.is_empty();
    {
        // What is left was replaced or is no longer in the log.
        let mut delete = conn.prepare_cached("DELETE FROM events WHERE id = ?1")?;
        for old in stored.values() {
            delete.execute([old.id])?;
        }
    }

    let mut insert = conn.prepare_cached(&format!(
        "INSERT INTO events ({COLUMNS}, session_id, seq, role, event_type, tool_name, content)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14,
                 ?15, ?16, ?17, ?18, ?19, ?20)"
    ))?;
    let mut update = conn.prepare_cached(&format!(
        "UPDATE events SET ({COLUMNS}) =
             (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
         WHERE id = ?15"
    ))?;
    let mut insert_body =
        conn.prepare_cached("INSERT INTO event_bodies (event_id, body) VALUES (?1, ?2)")?;
    let mut ids = Vec::with_capacity(events.len());
    for (new, old) in events.iter().zip(kept) {
        let d = new.details();
        let [input, output, read, write, write_1h] = d.tokens;
        let has_body = old.as_ref().is_some_and(|old| old.body.is_some());
        let id = match old {
            Some(old) if old.details == d => old.id,
            Some(old) => {
                update.execute(params![
                    d.timestamp,
                    d.model,
                    d.is_error,
                    input,
                    output,
                    read,
                    write,
                    write_1h,
                    d.rate_model,
                    d.speed,
                    d.reported_cost,
                    d.cost,
                    d.full_len,
                    d.tool_call_id,
                    old.id
                ])?;
                wrote = true;
                old.id
            }
            None => {
                let e = new.event;
                insert.execute(params![
                    d.timestamp,
                    d.model,
                    d.is_error,
                    input,
                    output,
                    read,
                    write,
                    write_1h,
                    d.rate_model,
                    d.speed,
                    d.reported_cost,
                    d.cost,
                    d.full_len,
                    d.tool_call_id,
                    session,
                    e.seq,
                    e.role,
                    e.event_type,
                    e.tool_name,
                    e.content
                ])?;
                wrote = true;
                conn.last_insert_rowid()
            }
        };
        if let Some(body) = new.body.filter(|_| !has_body) {
            insert_body.execute(params![id, zstd::encode_all(body.as_bytes(), 3)?])?;
        }
        ids.push(id);
    }
    Ok((ids, wrote))
}

/// Make the stored tool calls of a session, from `from` on, equal to its
/// tool_use events.
pub fn write_tool_calls(
    conn: &Connection,
    session: &str,
    events: &[ParsedEvent],
    from: i64,
) -> Result<()> {
    let failed: std::collections::HashSet<&str> = events
        .iter()
        .filter(|e| e.event_type == "tool_result" && e.is_error)
        .filter_map(|e| e.tool_result_for.as_deref())
        .collect();
    let mut seen = std::collections::HashSet::new();
    // Tool name, failed, time.
    let mut calls: HashMap<i64, (&str, bool, Option<&str>)> = HashMap::new();
    for e in events.iter().filter(|e| e.event_type == "tool_use") {
        let Some(tool) = e.tool_name.as_deref() else {
            continue;
        };
        // An id that appears twice belongs to the first call.
        let result_failed = e
            .tool_call_id
            .as_deref()
            .is_some_and(|id| !id.trim().is_empty() && seen.insert(id) && failed.contains(id));
        calls.insert(
            e.seq,
            (tool, e.is_error || result_failed, e.timestamp.as_deref()),
        );
    }

    let mut stale = Vec::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT id, event_seq, tool_name, is_error, timestamp FROM tool_calls
             WHERE session_id = ?1 AND event_seq >= ?2",
        )?;
        let mut rows = stmt.query(params![session, from])?;
        while let Some(r) = rows.next()? {
            let (seq, name): (i64, String) = (r.get(1)?, r.get(2)?);
            let (is_error, time): (i64, Option<String>) = (r.get(3)?, r.get(4)?);
            if calls.get(&seq) == Some(&(name.as_str(), is_error != 0, time.as_deref())) {
                calls.remove(&seq);
            } else {
                stale.push(r.get::<_, i64>(0)?);
            }
        }
    }
    let mut delete = conn.prepare_cached("DELETE FROM tool_calls WHERE id = ?1")?;
    for id in stale {
        delete.execute([id])?;
    }
    let mut insert = conn.prepare_cached(
        "INSERT INTO tool_calls (session_id, event_seq, tool_name, is_error, timestamp)
         VALUES (?1, ?2, ?3, ?4, ?5)",
    )?;
    let mut calls: Vec<_> = calls.into_iter().collect();
    calls.sort_unstable_by_key(|(seq, _)| *seq);
    for (seq, (tool, is_error, time)) in calls {
        insert.execute(params![session, seq, tool, is_error, time])?;
    }
    // A call before `from` can fail after it.
    let mut fail_earlier = conn.prepare_cached(
        "UPDATE tool_calls SET is_error = 1
         WHERE session_id = ?1 AND is_error = 0 AND event_seq = (
             SELECT MIN(seq) FROM events
             WHERE session_id = ?1 AND event_type = 'tool_use' AND tool_call_id = ?2 AND seq < ?3)",
    )?;
    if from > i64::MIN {
        for id in failed.difference(&seen) {
            fail_earlier.execute(params![session, id, from])?;
        }
    }
    Ok(())
}
