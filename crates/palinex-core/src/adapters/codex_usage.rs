//! Token usage in Codex session logs.
//!
//! Codex logs running totals that it repeats, resets on resume and copies into
//! forked sessions. The rules that find each request exactly once are ported
//! from T3 Code's reader (MIT, see NOTICE).

use serde_json::Value;

/// Input, cached input, cache write, output, reasoning, total. Input includes
/// both cache counts, and output includes reasoning.
type Counts = [i64; 6];

#[derive(Debug, Clone, PartialEq)]
pub struct Request {
    pub time_ms: i64,
    pub model: String,
    /// `fast` or `ultrafast`.
    pub speed: Option<&'static str>,
    pub input: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    pub output: i64,
}

/// What a request is billed as, fixed when its line is read.
#[derive(Clone)]
struct Pending {
    time_ms: i64,
    model: String,
    speed: Option<&'static str>,
    counts: Counts,
}

impl Pending {
    fn into_request(self) -> Request {
        let [input, cached, written, output, ..] = self.counts;
        Request {
            time_ms: self.time_ms,
            model: self.model,
            speed: self.speed,
            input: input - cached - written,
            cache_read: cached,
            cache_write: written,
            output,
        }
    }
}

#[derive(Default, Clone)]
pub struct Reader {
    model: String,
    speed: Option<&'static str>,
    saw_session: bool,
    /// Last running total, and when it was last set.
    baseline: Option<Counts>,
    baseline_ms: Option<i64>,
    last_request: Option<Counts>,
    /// The request that opened the current run of totals.
    sequence_start: Option<(i64, Counts)>,
    /// Requests seen in the ledger but not yet in a running total.
    pending: Vec<Pending>,
    /// The ledger names every request, so running totals add nothing.
    ledger_active: bool,
    /// Time of the last line copied from the parent of a fork.
    fork_copy_ms: Option<i64>,
}

/// Copied history is written in one burst. New usage follows a model turn.
const FORK_COPY_MAX_GAP_MS: i64 = 1000;

fn counts(value: Option<&Value>) -> Option<Counts> {
    let usage = value?.as_object()?;
    let field = |name: &str, missing: i64| match usage.get(name) {
        None => Some(missing),
        Some(v) => v.as_i64().filter(|n| *n >= 0),
    };
    let input = usage.get("input_tokens")?.as_i64()?;
    let output = usage.get("output_tokens")?.as_i64()?;
    valid([
        input,
        field("cached_input_tokens", 0)?,
        field("cache_write_input_tokens", 0)?,
        output,
        field("reasoning_output_tokens", 0)?,
        field("total_tokens", input + output)?,
    ])
}

fn valid(c: Counts) -> Option<Counts> {
    let [input, cached, written, output, reasoning, total] = c;
    (c.iter().all(|n| *n >= 0)
        && cached + written <= input
        && reasoning <= output
        && total >= input + output)
        .then_some(c)
}

fn combine(a: Counts, b: Counts, op: fn(i64, i64) -> i64) -> Counts {
    std::array::from_fn(|i| op(a[i], b[i]))
}

fn sub(a: Counts, b: Counts) -> Counts {
    combine(a, b, |x, y| x - y)
}

fn add(a: Counts, b: Counts) -> Counts {
    combine(a, b, |x, y| x + y)
}

fn time_ms(line: &Value) -> Option<i64> {
    let text = line.get("timestamp")?.as_str()?;
    let time = chrono::DateTime::parse_from_rfc3339(text).ok()?;
    Some(time.timestamp_millis())
}

impl Reader {
    /// Read one log line. Returns the requests it accounts for.
    pub fn read(&mut self, line: &Value) -> Vec<Request> {
        let Some(payload) = line.get("payload").filter(|p| p.is_object()) else {
            return Vec::new();
        };
        let text = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_string);
        match line.get("type").and_then(Value::as_str) {
            Some("session_meta") => {
                // Later ones are copied from the parent of a fork.
                if !std::mem::replace(&mut self.saw_session, true) {
                    if let Some(model) = text(payload, "model") {
                        self.model = model;
                    }
                    let forked = text(payload, "forked_from_id").is_some()
                        || payload
                            .pointer("/source/subagent/thread_spawn/parent_thread_id")
                            .is_some_and(Value::is_string);
                    self.fork_copy_ms = time_ms(line).filter(|_| forked);
                }
                return Vec::new();
            }
            Some("turn_context") => {
                self.ledger_active = false;
                if let Some(model) = text(payload, "model") {
                    self.model = model;
                }
                return Vec::new();
            }
            Some("token_usage_record") => return self.read_ledger(line, payload),
            _ => {}
        }
        match payload.get("type").and_then(Value::as_str) {
            Some("thread_settings_applied") => {
                if let Some(settings) = payload.get("thread_settings").filter(|s| s.is_object()) {
                    self.speed = match settings.get("service_tier").and_then(Value::as_str) {
                        Some("priority" | "fast") => Some("fast"),
                        Some("ultrafast") => Some("ultrafast"),
                        _ => None,
                    };
                }
                Vec::new()
            }
            Some("token_count") => self.read_totals(line, payload).unwrap_or_default(),
            _ => Vec::new(),
        }
    }

    fn request(&self, time_ms: i64, counts: Counts) -> Pending {
        Pending {
            time_ms,
            model: self.model.clone(),
            speed: self.speed,
            counts,
        }
    }

    fn set_baseline(&mut self, total: Counts, time: i64) {
        self.baseline = Some(total);
        self.baseline_ms = Some(self.baseline_ms.map_or(time, |t| t.max(time)));
    }

    /// A total reported by Codex replaces everything tracked up to it.
    fn rebase(&mut self, total: Counts, time: i64) {
        self.set_baseline(total, time);
        self.pending.clear();
        if total[0] + total[3] == 0 {
            self.sequence_start = None;
        }
    }

    fn is_fork_copy(&mut self, time: i64) -> bool {
        match self.fork_copy_ms {
            Some(previous) if time - previous < FORK_COPY_MAX_GAP_MS => {
                self.fork_copy_ms = Some(time);
                true
            }
            Some(_) => {
                self.fork_copy_ms = None;
                self.last_request = None;
                false
            }
            None => false,
        }
    }

    /// The request ledger reports spending that running totals can leave out.
    fn read_ledger(&mut self, line: &Value, payload: &Value) -> Vec<Request> {
        let (Some(time), Some(usage)) = (time_ms(line), counts(payload.get("usage"))) else {
            return Vec::new();
        };
        if self.model.is_empty() || self.is_fork_copy(time) {
            return Vec::new();
        }
        let request = self.request(time, usage);
        let identified = payload
            .get("response_id")
            .and_then(Value::as_str)
            .is_some_and(|id| !id.is_empty());
        self.ledger_active = identified;
        self.pending.push(request);
        if !identified {
            return Vec::new();
        }
        let requests = std::mem::take(&mut self.pending);
        let total = requests
            .iter()
            .fold(self.baseline.unwrap_or_default(), |sum, r| {
                add(sum, r.counts)
            });
        self.set_baseline(total, time);
        requests.into_iter().map(Pending::into_request).collect()
    }

    fn read_totals(&mut self, line: &Value, payload: &Value) -> Option<Vec<Request>> {
        let info = payload.get("info").filter(|i| i.is_object())?;
        let time = time_ms(line)?;
        if self.model.is_empty() {
            return None;
        }
        let raw_total = info.get("total_token_usage").filter(|t| !t.is_null());
        let total = counts(raw_total);
        let last = match info.get("last_token_usage").filter(|l| !l.is_null()) {
            Some(last) => counts(Some(last)),
            // Old versions logged only the running total.
            None => total.map(|t| match self.baseline {
                Some(previous) => valid(sub(t, previous)).unwrap_or(t),
                None => t,
            }),
        };

        if self.is_fork_copy(time) {
            // Counted in the parent already, but the totals continue from here.
            if let Some(total) = total {
                self.rebase(total, time);
            } else if let Some(last) = last {
                if raw_total.is_none() && self.last_request != Some(last) {
                    self.set_baseline(add(self.baseline.unwrap_or_default(), last), time);
                }
            }
            self.last_request = last;
            return None;
        }
        if self.ledger_active {
            if let Some(total) = total {
                self.rebase(total, time);
            }
            return None;
        }

        let previous = self.baseline;
        let previous_ms = self.baseline_ms;
        let pending = self.pending.clone();
        if let Some(total) = total {
            self.rebase(total, time);
        }
        let last = last.filter(|_| raw_total.is_none() || total.is_some())?;
        if last[0] + last[3] == 0 {
            // Reports the size of the context, not a request.
            self.last_request = None;
            return None;
        }
        if total.is_some() && total == previous {
            return None;
        }
        if last[5] != last[0] + last[3] {
            return None;
        }

        let mut requests = Vec::new();
        if let Some(total) = total {
            // A session resumed in a new process starts counting again.
            let restarted = total == last;
            if restarted && self.sequence_start == Some((time, last)) {
                self.baseline = previous;
                self.baseline_ms = previous_ms;
                return None;
            }
            let lowered = previous.is_some_and(|p| total.iter().zip(p).any(|(t, p)| *t < p));
            let rewound = lowered && previous_ms.is_some_and(|p| time > p);
            let reconciled = match previous {
                Some(previous) if !rewound => sub(total, previous) == last,
                _ => valid(sub(total, last)).is_some(),
            };
            if !restarted && !reconciled {
                let Some(bridged) = bridge(previous, total, last, &pending) else {
                    // An old total written again is not the next baseline.
                    let replayed = previous_ms.is_some_and(|p| {
                        time < p || (time == p && lowered && total[0] + total[3] > 0)
                    });
                    if replayed {
                        self.baseline = previous;
                        self.baseline_ms = previous_ms;
                        self.pending = pending;
                    }
                    return None;
                };
                requests = bridged;
            }
            if restarted {
                self.sequence_start = Some((time, last));
            }
        } else {
            if self.last_request == Some(last) {
                return None;
            }
            self.set_baseline(add(previous.unwrap_or_default(), last), time);
        }
        self.last_request = Some(last);
        requests.push(self.request(time, last));
        Some(requests.into_iter().map(Pending::into_request).collect())
    }
}

/// Requests of an interrupted turn that no running total reported. They count
/// only when together they explain the whole gap.
fn bridge(
    previous: Option<Counts>,
    total: Counts,
    last: Counts,
    pending: &[Pending],
) -> Option<Vec<Pending>> {
    let sum = pending
        .iter()
        .fold(Counts::default(), |sum, r| add(sum, r.counts));
    if pending.is_empty() || sub(total, previous?) != sum {
        return None;
    }
    let mut requests = pending.to_vec();
    let newest = requests.last_mut()?;
    newest.counts = valid(sub(newest.counts, last))?;
    requests.retain(|r| r.counts[0] + r.counts[3] > 0);
    Some(requests)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn at(second: u32) -> String {
        format!("2026-01-01T00:00:{second:02}Z")
    }

    fn model(second: u32) -> Value {
        json!({"timestamp": at(second), "type": "turn_context", "payload": {"model": "gpt-6"}})
    }

    fn usage(input: i64, cached: i64, output: i64) -> Value {
        json!({"input_tokens": input, "cached_input_tokens": cached, "output_tokens": output})
    }

    fn count(second: u32, last: Value, total: Value) -> Value {
        json!({"timestamp": at(second), "type": "event_msg", "payload": {
            "type": "token_count",
            "info": {"last_token_usage": last, "total_token_usage": total}
        }})
    }

    fn read(lines: &[Value]) -> Vec<(i64, i64, i64)> {
        let mut reader = Reader::default();
        lines
            .iter()
            .flat_map(|line| reader.read(line))
            .map(|r| (r.input, r.cache_read, r.output))
            .collect()
    }

    #[test]
    fn repeated_totals_count_once_and_a_resume_counts_again() {
        let seen = read(&[
            model(0),
            count(1, usage(100, 40, 10), usage(100, 40, 10)),
            count(2, usage(100, 40, 10), usage(100, 40, 10)),
            count(3, usage(200, 90, 20), usage(300, 130, 30)),
            // Context size after a compaction.
            count(4, usage(0, 0, 0), usage(300, 130, 30)),
            // The totals start again in a new process.
            count(9, usage(50, 0, 5), usage(50, 0, 5)),
        ]);
        assert_eq!(seen, [(60, 40, 10), (110, 90, 20), (50, 0, 5)]);
    }

    #[test]
    fn a_fork_does_not_count_its_copied_history() {
        let fork = json!({"timestamp": at(0), "type": "session_meta",
            "payload": {"id": "child", "forked_from_id": "parent"}});
        let seen = read(&[
            fork,
            model(0),
            count(0, usage(100, 0, 10), usage(100, 0, 10)),
            count(8, usage(30, 0, 3), usage(130, 0, 13)),
        ]);
        assert_eq!(seen, [(30, 0, 3)]);
    }

    #[test]
    fn the_request_ledger_replaces_running_totals() {
        let ledger = json!({"timestamp": at(1), "type": "token_usage_record",
            "payload": {"response_id": "r1", "usage": usage(100, 0, 10)}});
        let tier = json!({"timestamp": at(0), "type": "event_msg", "payload": {
            "type": "thread_settings_applied", "thread_settings": {"service_tier": "priority"}}});
        let mut reader = Reader::default();
        reader.read(&model(0));
        reader.read(&tier);
        let requests = reader.read(&ledger);
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].speed, Some("fast"));
        let totals = count(2, usage(100, 0, 10), usage(100, 0, 10));
        assert!(reader.read(&totals).is_empty());
    }
}
