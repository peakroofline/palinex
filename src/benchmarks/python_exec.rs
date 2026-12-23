//! Executable Python capability benchmark family (`python_exec`).
//!
//! Five self-contained Python standard-library tasks covering core engineering
//! capabilities. Each task runs inside a fresh temporary directory with a
//! stripped environment and a strict timeout. Local execution requires the
//! explicit `allow_local_exec` opt-in, matching the `git_patch_test` safety
//! policy.

use std::cell::Cell;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::builder::{get_benchmark_detail, get_full_tasks};
use super::schema::{now_rfc3339, BenchmarkDetail};
use super::verifiers::{validate_task_with_options, VerificationOutcome};

const DEFAULT_TIMEOUT_SECS: u64 = 15;
const MAX_TIMEOUT_SECS: u64 = 120;
const MAX_CAPTURE_BYTES: usize = 64 * 1024;
const TAIL_CHARS: usize = 4000;

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);
static PYTHON_LAUNCHER: OnceLock<Option<PythonLauncher>> = OnceLock::new();

thread_local! {
    static THREAD_PYTHON_SPAWNS: Cell<u64> = const { Cell::new(0) };
}

fn record_python_spawn() {
    THREAD_PYTHON_SPAWNS.with(|c| c.set(c.get() + 1));
}

#[cfg(test)]
fn thread_python_spawn_count() -> u64 {
    THREAD_PYTHON_SPAWNS.with(|c| c.get())
}

// ---------------------------------------------------------------------------
// Task catalog
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct PythonExecTaskSpec {
    pub task_id: &'static str,
    pub capability: &'static str,
    pub title: &'static str,
    pub difficulty: &'static str,
    pub summary: &'static str,
    pub prompt: &'static str,
    pub starter_code: &'static str,
    #[allow(dead_code)]
    pub public_tests: &'static str,
    pub hidden_tests: &'static str,
    pub reference_solution: &'static str,
    pub mutants: &'static [(&'static str, &'static str)],
    pub mode: &'static str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PythonExecCatalogEntry {
    pub task_id: String,
    pub capability: String,
    pub title: String,
    pub difficulty: String,
    pub mode: String,
    pub summary: String,
    pub python_available: bool,
}

static CATALOG: &[PythonExecTaskSpec] = &[
    PythonExecTaskSpec {
        task_id: "py_func_impl",
        capability: "function_implementation",
        title: "Merge active UTC intervals with idle-gap cap",
        difficulty: "medium",
        summary: "Implement merge_active_intervals(intervals, cap_secs) with sorting, invalid-interval filtering, and idle-gap merging.",
        mode: "implement",
        prompt: r#"Implement `merge_active_intervals(intervals, cap_secs)` in `solution.py`.

Contract:
- `intervals` is a list of `(start, end)` integer pairs in UTC epoch seconds. Input may be empty, unsorted, and may contain contained or duplicate intervals.
- Ignore any interval where `end <= start` (zero or negative delta).
- Sort valid intervals by `(start, end)` ascending.
- Merge intervals that overlap, touch, or are separated by an idle gap of at most `cap_secs` seconds (`next_start - current_end <= cap_secs`). Treat a negative `cap_secs` as `0`.
- Return a sorted list of merged `(start, end)` tuples. Do not mutate the input list.
- Use only the Python standard library.

Public examples:
assert merge_active_intervals([], 30) == []
assert merge_active_intervals([(100, 200), (150, 260)], 0) == [(100, 260)]
assert merge_active_intervals([(100, 200), (220, 300)], 30) == [(100, 300)]
assert merge_active_intervals([(100, 200), (231, 300)], 30) == [(100, 200), (231, 300)]

Return only the complete Python source code for `solution.py` (in a fenced ```python block or a JSON `{"response": "..."}` field)."#,
        starter_code: r#"def merge_active_intervals(intervals, cap_secs):
    """Merge overlapping UTC timestamp intervals."""
    ordered = sorted(intervals)
    merged = []
    for start, end in ordered:
        if not merged or start > merged[-1][1]:
            merged.append((start, end))
        else:
            prev_start, prev_end = merged[-1]
            merged[-1] = (prev_start, max(prev_end, end))
    return merged
"#,
        public_tests: r#"assert merge_active_intervals([], 30) == []
assert merge_active_intervals([(100, 200), (150, 260)], 0) == [(100, 260)]
assert merge_active_intervals([(100, 200), (220, 300)], 30) == [(100, 300)]
assert merge_active_intervals([(100, 200), (231, 300)], 30) == [(100, 200), (231, 300)]
"#,
        hidden_tests: r#"import unittest

from solution import merge_active_intervals


class TestMergeActiveIntervals(unittest.TestCase):
    def test_empty_input(self):
        self.assertEqual(merge_active_intervals([], 30), [])

    def test_overlapping_and_touching(self):
        self.assertEqual(
            merge_active_intervals([(100, 200), (150, 260), (260, 300)], 0),
            [(100, 300)],
        )

    def test_idle_cap_boundary_merges_and_splits(self):
        self.assertEqual(
            merge_active_intervals([(100, 200), (230, 260)], 30),
            [(100, 260)],
        )
        self.assertEqual(
            merge_active_intervals([(100, 200), (231, 260)], 30),
            [(100, 200), (231, 260)],
        )

    def test_out_of_order_and_contained(self):
        self.assertEqual(
            merge_active_intervals([(500, 600), (100, 400), (120, 200), (50, 80)], 0),
            [(50, 80), (100, 400), (500, 600)],
        )

    def test_negative_delta_ignored_and_negative_cap(self):
        self.assertEqual(
            merge_active_intervals([(300, 250), (10, 10), (5, 8)], -5),
            [(5, 8)],
        )


if __name__ == "__main__":
    unittest.main()
"#,
        reference_solution: r#"def merge_active_intervals(intervals, cap_secs):
    cap = cap_secs if cap_secs > 0 else 0
    cleaned = [(start, end) for start, end in intervals if end > start]
    cleaned.sort(key=lambda pair: (pair[0], pair[1]))
    merged = []
    for start, end in cleaned:
        if not merged:
            merged.append((start, end))
            continue
        prev_start, prev_end = merged[-1]
        if start - prev_end <= cap:
            merged[-1] = (prev_start, max(prev_end, end))
        else:
            merged.append((start, end))
    return merged
"#,
        mutants: &[
            (
                "no_idle_cap",
                r#"def merge_active_intervals(intervals, cap_secs):
    cleaned = [(start, end) for start, end in intervals if end > start]
    cleaned.sort(key=lambda pair: (pair[0], pair[1]))
    merged = []
    for start, end in cleaned:
        if not merged:
            merged.append((start, end))
            continue
        prev_start, prev_end = merged[-1]
        if start <= prev_end:
            merged[-1] = (prev_start, max(prev_end, end))
        else:
            merged.append((start, end))
    return merged
"#,
            ),
            (
                "keeps_negative_deltas",
                r#"def merge_active_intervals(intervals, cap_secs):
    cap = cap_secs if cap_secs > 0 else 0
    ordered = sorted(intervals, key=lambda pair: (pair[0], pair[1]))
    merged = []
    for start, end in ordered:
        if not merged:
            merged.append((start, end))
            continue
        prev_start, prev_end = merged[-1]
        if start - prev_end <= cap:
            merged[-1] = (prev_start, max(prev_end, end))
        else:
            merged.append((start, end))
    return merged
"#,
            ),
            (
                "unsorted_input",
                r#"def merge_active_intervals(intervals, cap_secs):
    cap = cap_secs if cap_secs > 0 else 0
    merged = []
    for start, end in intervals:
        if end <= start:
            continue
        if not merged:
            merged.append((start, end))
            continue
        prev_start, prev_end = merged[-1]
        if start - prev_end <= cap:
            merged[-1] = (prev_start, max(prev_end, end))
        else:
            merged.append((start, end))
    return merged
"#,
            ),
        ],
    },
    PythonExecTaskSpec {
        task_id: "py_bug_repair",
        capability: "bug_repair",
        title: "Repair layered configuration resolution for falsy values",
        difficulty: "medium",
        summary: "Fix resolve_layered_config(layers, defaults) so falsy values such as 0, False, empty string, and None override correctly.",
        mode: "implement",
        prompt: r#"Repair `resolve_layered_config(layers, defaults)` in `solution.py` so it resolves configuration layers correctly.

Contract:
- `defaults` is a dict of default key/value pairs.
- `layers` is a list of dicts ordered from lowest priority to highest priority; later layers override earlier layers and defaults.
- A key that is present in a layer overrides lower layers and defaults even when its value is falsy (`0`, `False`, `""`, or `None`).
- Missing keys in a layer do not override existing values.
- Do not mutate `defaults` or any layer dict. Return a new dict.
- Use only the Python standard library.

The starter implementation has correctness issues. Fix them.

Public examples:
assert resolve_layered_config([], {"retries": 0}) == {"retries": 0}
assert resolve_layered_config([{"enabled": False}], {"enabled": True}) == {"enabled": False}
assert resolve_layered_config([{"mode": "fast"}, {"mode": "safe"}], {"mode": "default"}) == {"mode": "safe"}

Return only the complete Python source code for `solution.py` (in a fenced ```python block or a JSON `{"response": "..."}` field)."#,
        starter_code: r#"def resolve_layered_config(layers, defaults):
    """Resolve configuration layers from lowest to highest priority."""
    resolved = {}
    for key, value in defaults.items():
        if value:
            resolved[key] = value
    for layer in layers:
        for key, value in layer.items():
            if value:
                resolved[key] = value
    return resolved
"#,
        public_tests: r#"assert resolve_layered_config([], {"retries": 0}) == {"retries": 0}
assert resolve_layered_config([{"enabled": False}], {"enabled": True}) == {"enabled": False}
assert resolve_layered_config([{"mode": "fast"}, {"mode": "safe"}], {"mode": "default"}) == {"mode": "safe"}
"#,
        hidden_tests: r#"import unittest

from solution import resolve_layered_config


class TestResolveLayeredConfig(unittest.TestCase):
    def test_falsy_defaults_are_preserved(self):
        defaults = {"retries": 0, "enabled": False, "prefix": "", "name": "svc"}
        self.assertEqual(
            resolve_layered_config([], defaults),
            {"retries": 0, "enabled": False, "prefix": "", "name": "svc"},
        )

    def test_falsy_layer_values_override(self):
        defaults = {"retries": 3, "enabled": True, "prefix": "prod"}
        layers = [
            {"retries": 0},
            {"enabled": False, "prefix": ""},
        ]
        self.assertEqual(
            resolve_layered_config(layers, defaults),
            {"retries": 0, "enabled": False, "prefix": ""},
        )

    def test_later_layers_override_earlier_and_none_overrides(self):
        layers = [
            {"mode": "fast", "timeout": 10},
            {"mode": "safe", "timeout": None},
            {"extra": 0},
        ]
        self.assertEqual(
            resolve_layered_config(layers, {"mode": "default", "timeout": 5}),
            {"mode": "safe", "timeout": None, "extra": 0},
        )

    def test_inputs_are_not_mutated(self):
        defaults = {"a": 1}
        layers = [{"a": 0}]
        result = resolve_layered_config(layers, defaults)
        self.assertEqual(result, {"a": 0})
        self.assertEqual(defaults, {"a": 1})
        self.assertEqual(layers, [{"a": 0}])


if __name__ == "__main__":
    unittest.main()
"#,
        reference_solution: r#"def resolve_layered_config(layers, defaults):
    resolved = dict(defaults)
    for layer in layers:
        resolved.update(layer)
    return resolved
"#,
        mutants: &[
            (
                "defaults_only_truthy",
                r#"def resolve_layered_config(layers, defaults):
    resolved = {}
    for key, value in defaults.items():
        if value:
            resolved[key] = value
    for layer in layers:
        resolved.update(layer)
    return resolved
"#,
            ),
            (
                "drops_falsy_overrides",
                r#"def resolve_layered_config(layers, defaults):
    resolved = dict(defaults)
    for layer in layers:
        for key, value in layer.items():
            if value:
                resolved[key] = value
    return resolved
"#,
            ),
            (
                "reversed_priority",
                r#"def resolve_layered_config(layers, defaults):
    resolved = dict(defaults)
    for layer in reversed(layers):
        resolved.update(layer)
    return resolved
"#,
            ),
        ],
    },
    PythonExecTaskSpec {
        task_id: "py_regression_preserve",
        capability: "regression_preservation",
        title: "Add cache token accounting without regressing event deduplication",
        difficulty: "medium",
        summary: "Extend parse_and_dedupe_events(rows) with separate cache token totals while preserving legacy model fallback and first-seen deduplication.",
        mode: "implement",
        prompt: r#"Extend `parse_and_dedupe_events(rows)` in `solution.py` to add cache-separate token accounting while preserving all existing behavior.

Contract:
- `rows` is a list of event dicts. Rows without a non-empty `event_id` are ignored.
- Deduplicate by `event_id` using deterministic first-seen order: the first row for an event id is kept, and later rows with the same id are ignored completely (including for totals).
- A missing, `None`, or empty `model` value maps to the model name `"unknown"`.
- `input_tokens` and `output_tokens` default to `0` when missing or `None`.
- Add `cache_read_tokens` and `cache_write_tokens` fields. Each defaults to `0` when missing or `None`.
- Cache tokens must be tracked separately: never add cache tokens into `input_tokens` or `output_tokens`.
- Return:
  `{"events": [{"event_id": ..., "model": ..., "input_tokens": ..., "output_tokens": ..., "cache_read_tokens": ..., "cache_write_tokens": ...}, ...], "totals": {"input_tokens": ..., "output_tokens": ..., "cache_read_tokens": ..., "cache_write_tokens": ...}}`
- Empty `rows` returns empty `events` and all-zero totals.
- Use only the Python standard library.

Public examples:
result = parse_and_dedupe_events([])
assert result["events"] == []
assert result["totals"] == {"input_tokens": 0, "output_tokens": 0, "cache_read_tokens": 0, "cache_write_tokens": 0}
result = parse_and_dedupe_events([{"event_id": "e1", "input_tokens": 5, "output_tokens": 2, "cache_read_tokens": 3}])
assert result["events"][0]["model"] == "unknown"
assert result["totals"]["cache_read_tokens"] == 3

Return only the complete Python source code for `solution.py` (in a fenced ```python block or a JSON `{"response": "..."}` field)."#,
        starter_code: r#"def parse_and_dedupe_events(rows):
    """Parse event rows and deduplicate by event_id (first occurrence wins)."""
    events = []
    seen = set()
    input_total = 0
    output_total = 0
    for row in rows:
        event_id = row.get("event_id")
        if not event_id:
            continue
        if event_id in seen:
            continue
        seen.add(event_id)
        model = row.get("model") or "unknown"
        input_tokens = int(row.get("input_tokens") or 0)
        output_tokens = int(row.get("output_tokens") or 0)
        events.append({
            "event_id": event_id,
            "model": model,
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
        })
        input_total += input_tokens
        output_total += output_tokens
    return {
        "events": events,
        "totals": {
            "input_tokens": input_total,
            "output_tokens": output_total,
        },
    }
"#,
        public_tests: r#"result = parse_and_dedupe_events([])
assert result["events"] == []
assert result["totals"] == {"input_tokens": 0, "output_tokens": 0, "cache_read_tokens": 0, "cache_write_tokens": 0}
result = parse_and_dedupe_events([{"event_id": "e1", "input_tokens": 5, "output_tokens": 2, "cache_read_tokens": 3}])
assert result["events"][0]["model"] == "unknown"
assert result["totals"]["cache_read_tokens"] == 3
"#,
        hidden_tests: r#"import unittest

from solution import parse_and_dedupe_events


class TestParseAndDedupeEvents(unittest.TestCase):
    def test_empty_rows(self):
        self.assertEqual(
            parse_and_dedupe_events([]),
            {
                "events": [],
                "totals": {
                    "input_tokens": 0,
                    "output_tokens": 0,
                    "cache_read_tokens": 0,
                    "cache_write_tokens": 0,
                },
            },
        )

    def test_missing_model_and_first_seen_dedupe(self):
        rows = [
            {"event_id": "e1", "input_tokens": 10, "output_tokens": 5},
            {"event_id": "e2", "model": "alpha", "input_tokens": 7, "output_tokens": 3},
            {"event_id": "e1", "model": "beta", "input_tokens": 99, "output_tokens": 99},
            {"event_id": "e3", "model": "", "input_tokens": 2, "output_tokens": 1},
            {"event_id": "e4", "model": None, "input_tokens": 1, "output_tokens": 1},
        ]
        result = parse_and_dedupe_events(rows)
        self.assertEqual([e["event_id"] for e in result["events"]], ["e1", "e2", "e3", "e4"])
        self.assertEqual(
            [e["model"] for e in result["events"]],
            ["unknown", "alpha", "unknown", "unknown"],
        )
        self.assertEqual(result["events"][0]["input_tokens"], 10)
        self.assertEqual(result["totals"]["input_tokens"], 20)
        self.assertEqual(result["totals"]["output_tokens"], 10)
        self.assertEqual(result["totals"]["cache_read_tokens"], 0)
        self.assertEqual(result["totals"]["cache_write_tokens"], 0)

    def test_cache_tokens_tracked_separately(self):
        rows = [
            {
                "event_id": "c1",
                "model": "alpha",
                "input_tokens": 100,
                "output_tokens": 20,
                "cache_read_tokens": 40,
                "cache_write_tokens": 5,
            },
            {
                "event_id": "c2",
                "model": "alpha",
                "input_tokens": 50,
                "output_tokens": 10,
                "cache_read_tokens": 15,
            },
            {
                "event_id": "c3",
                "model": "beta",
                "input_tokens": 0,
                "output_tokens": 4,
                "cache_write_tokens": 7,
            },
        ]
        result = parse_and_dedupe_events(rows)
        self.assertEqual(result["totals"]["input_tokens"], 150)
        self.assertEqual(result["totals"]["output_tokens"], 34)
        self.assertEqual(result["totals"]["cache_read_tokens"], 55)
        self.assertEqual(result["totals"]["cache_write_tokens"], 12)
        self.assertEqual(result["events"][0]["cache_read_tokens"], 40)
        self.assertEqual(result["events"][0]["cache_write_tokens"], 5)
        self.assertEqual(result["events"][1]["cache_read_tokens"], 15)
        self.assertEqual(result["events"][1]["cache_write_tokens"], 0)
        self.assertEqual(result["events"][2]["cache_read_tokens"], 0)
        self.assertEqual(result["events"][2]["cache_write_tokens"], 7)


if __name__ == "__main__":
    unittest.main()
"#,
        reference_solution: r#"def parse_and_dedupe_events(rows):
    events = []
    seen = set()
    input_total = 0
    output_total = 0
    cache_read_total = 0
    cache_write_total = 0
    for row in rows:
        event_id = row.get("event_id")
        if not event_id:
            continue
        if event_id in seen:
            continue
        seen.add(event_id)
        model = row.get("model") or "unknown"
        input_tokens = int(row.get("input_tokens") or 0)
        output_tokens = int(row.get("output_tokens") or 0)
        cache_read_tokens = int(row.get("cache_read_tokens") or 0)
        cache_write_tokens = int(row.get("cache_write_tokens") or 0)
        events.append({
            "event_id": event_id,
            "model": model,
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
            "cache_read_tokens": cache_read_tokens,
            "cache_write_tokens": cache_write_tokens,
        })
        input_total += input_tokens
        output_total += output_tokens
        cache_read_total += cache_read_tokens
        cache_write_total += cache_write_tokens
    return {
        "events": events,
        "totals": {
            "input_tokens": input_total,
            "output_tokens": output_total,
            "cache_read_tokens": cache_read_total,
            "cache_write_tokens": cache_write_total,
        },
    }
"#,
        mutants: &[
            (
                "folds_cache_into_input",
                r#"def parse_and_dedupe_events(rows):
    events = []
    seen = set()
    input_total = 0
    output_total = 0
    cache_read_total = 0
    cache_write_total = 0
    for row in rows:
        event_id = row.get("event_id")
        if not event_id or event_id in seen:
            continue
        seen.add(event_id)
        model = row.get("model") or "unknown"
        input_tokens = int(row.get("input_tokens") or 0)
        output_tokens = int(row.get("output_tokens") or 0)
        cache_read_tokens = int(row.get("cache_read_tokens") or 0)
        cache_write_tokens = int(row.get("cache_write_tokens") or 0)
        events.append({
            "event_id": event_id,
            "model": model,
            "input_tokens": input_tokens + cache_read_tokens,
            "output_tokens": output_tokens,
            "cache_read_tokens": cache_read_tokens,
            "cache_write_tokens": cache_write_tokens,
        })
        input_total += input_tokens + cache_read_tokens
        output_total += output_tokens
        cache_read_total += cache_read_tokens
        cache_write_total += cache_write_tokens
    return {
        "events": events,
        "totals": {
            "input_tokens": input_total,
            "output_tokens": output_total,
            "cache_read_tokens": cache_read_total,
            "cache_write_tokens": cache_write_total,
        },
    }
"#,
            ),
            (
                "dedupes_last_seen",
                r#"def parse_and_dedupe_events(rows):
    events_by_id = {}
    for row in rows:
        event_id = row.get("event_id")
        if not event_id:
            continue
        model = row.get("model") or "unknown"
        events_by_id[event_id] = {
            "event_id": event_id,
            "model": model,
            "input_tokens": int(row.get("input_tokens") or 0),
            "output_tokens": int(row.get("output_tokens") or 0),
            "cache_read_tokens": int(row.get("cache_read_tokens") or 0),
            "cache_write_tokens": int(row.get("cache_write_tokens") or 0),
        }
    events = list(events_by_id.values())
    totals = {
        "input_tokens": sum(e["input_tokens"] for e in events),
        "output_tokens": sum(e["output_tokens"] for e in events),
        "cache_read_tokens": sum(e["cache_read_tokens"] for e in events),
        "cache_write_tokens": sum(e["cache_write_tokens"] for e in events),
    }
    return {"events": events, "totals": totals}
"#,
            ),
            (
                "drops_missing_model",
                r#"def parse_and_dedupe_events(rows):
    events = []
    seen = set()
    input_total = 0
    output_total = 0
    cache_read_total = 0
    cache_write_total = 0
    for row in rows:
        event_id = row.get("event_id")
        if not event_id or event_id in seen:
            continue
        seen.add(event_id)
        model = row.get("model") or ""
        input_tokens = int(row.get("input_tokens") or 0)
        output_tokens = int(row.get("output_tokens") or 0)
        cache_read_tokens = int(row.get("cache_read_tokens") or 0)
        cache_write_tokens = int(row.get("cache_write_tokens") or 0)
        events.append({
            "event_id": event_id,
            "model": model,
            "input_tokens": input_tokens,
            "output_tokens": output_tokens,
            "cache_read_tokens": cache_read_tokens,
            "cache_write_tokens": cache_write_tokens,
        })
        input_total += input_tokens
        output_total += output_tokens
        cache_read_total += cache_read_tokens
        cache_write_total += cache_write_tokens
    return {
        "events": events,
        "totals": {
            "input_tokens": input_total,
            "output_tokens": output_total,
            "cache_read_tokens": cache_read_total,
            "cache_write_tokens": cache_write_total,
        },
    }
"#,
            ),
        ],
    },
    PythonExecTaskSpec {
        task_id: "py_data_transform",
        capability: "data_transformation",
        title: "Roll up token usage across an inclusive UTC day window",
        difficulty: "hard",
        summary: "Implement rollup_utc_window(records, start_day, end_day) with inclusive UTC bounds, offset conversion, unknown model buckets, and zero-filled days.",
        mode: "implement",
        prompt: r#"Implement `rollup_utc_window(records, start_day, end_day)` in `solution.py`.

Contract:
- `start_day` and `end_day` are UTC calendar dates formatted as `"YYYY-MM-DD"`. The window `[start_day, end_day]` is inclusive on both ends.
- `records` is a list of dicts with `timestamp` (ISO-8601 string, may include `Z` or a numeric UTC offset), optional `model`, and optional `tokens` (default `0`).
- Convert each timestamp to UTC before assigning its calendar day. Midnight-crossing timestamps must roll up to the correct UTC day.
- Exclude records whose UTC day is outside `[start_day, end_day]`.
- A missing, `None`, or empty `model` maps to the bucket `"unknown"`.
- Return a dict with `"days"` containing one entry for every UTC day from `start_day` through `end_day` in chronological order, zero-filled for days with no records:
  `{"day": "YYYY-MM-DD", "total_tokens": int, "models": {model_or_unknown: int}}`
  and `"totals"`: `{"total_tokens": int, "models": {model_or_unknown: int}}`.
- If `start_day > end_day`, return `{"days": [], "totals": {"total_tokens": 0, "models": {}}}`.
- Use only the Python standard library.

Public examples:
result = rollup_utc_window([], "2026-03-01", "2026-03-02")
assert [d["day"] for d in result["days"]] == ["2026-03-01", "2026-03-02"]
assert result["totals"] == {"total_tokens": 0, "models": {}}
result = rollup_utc_window([{"timestamp": "2026-03-01T10:00:00Z", "model": "alpha", "tokens": 4}], "2026-03-01", "2026-03-01")
assert result["days"] == [{"day": "2026-03-01", "total_tokens": 4, "models": {"alpha": 4}}]

Return only the complete Python source code for `solution.py` (in a fenced ```python block or a JSON `{"response": "..."}` field)."#,
        starter_code: r#"from datetime import date, timedelta


def rollup_utc_window(records, start_day, end_day):
    """Roll up token usage by UTC day for [start_day, end_day]."""
    days = []
    current = date.fromisoformat(start_day)
    end = date.fromisoformat(end_day)
    by_day = {}
    while current < end:
        key = current.isoformat()
        by_day[key] = {"day": key, "total_tokens": 0, "models": {}}
        days.append(key)
        current += timedelta(days=1)
    totals_tokens = 0
    totals_models = {}
    for record in records:
        day_key = record["timestamp"][:10]
        if day_key not in by_day:
            continue
        model = record.get("model", "")
        tokens = int(record.get("tokens") or 0)
        bucket = by_day[day_key]
        bucket["total_tokens"] += tokens
        bucket["models"][model] = bucket["models"].get(model, 0) + tokens
        totals_tokens += tokens
        totals_models[model] = totals_models.get(model, 0) + tokens
    return {
        "days": [by_day[key] for key in days],
        "totals": {"total_tokens": totals_tokens, "models": totals_models},
    }
"#,
        public_tests: r#"result = rollup_utc_window([], "2026-03-01", "2026-03-02")
assert [d["day"] for d in result["days"]] == ["2026-03-01", "2026-03-02"]
assert result["totals"] == {"total_tokens": 0, "models": {}}
result = rollup_utc_window([{"timestamp": "2026-03-01T10:00:00Z", "model": "alpha", "tokens": 4}], "2026-03-01", "2026-03-01")
assert result["days"] == [{"day": "2026-03-01", "total_tokens": 4, "models": {"alpha": 4}}]
"#,
        hidden_tests: r#"import unittest

from solution import rollup_utc_window


class TestRollupUtcWindow(unittest.TestCase):
    def test_inclusive_boundaries_and_zero_fill(self):
        records = [
            {"timestamp": "2026-03-01T00:00:00Z", "model": "alpha", "tokens": 10},
            {"timestamp": "2026-03-03T23:59:59Z", "model": "beta", "tokens": 5},
            {"timestamp": "2026-02-28T23:59:59Z", "model": "alpha", "tokens": 100},
            {"timestamp": "2026-03-04T00:00:00Z", "model": "alpha", "tokens": 100},
        ]
        result = rollup_utc_window(records, "2026-03-01", "2026-03-03")
        self.assertEqual(
            [d["day"] for d in result["days"]],
            ["2026-03-01", "2026-03-02", "2026-03-03"],
        )
        self.assertEqual([d["total_tokens"] for d in result["days"]], [10, 0, 5])
        self.assertEqual(result["days"][1]["models"], {})
        self.assertEqual(
            result["totals"],
            {"total_tokens": 15, "models": {"alpha": 10, "beta": 5}},
        )

    def test_midnight_crossing_offsets_convert_to_utc(self):
        records = [
            {"timestamp": "2026-03-01T23:30:00-02:00", "model": "alpha", "tokens": 7},
            {"timestamp": "2026-03-02T00:30:00+02:00", "model": "alpha", "tokens": 3},
        ]
        result = rollup_utc_window(records, "2026-03-01", "2026-03-02")
        self.assertEqual([d["total_tokens"] for d in result["days"]], [3, 7])
        self.assertEqual(result["days"][0]["models"], {"alpha": 3})
        self.assertEqual(result["days"][1]["models"], {"alpha": 7})
        self.assertEqual(result["totals"], {"total_tokens": 10, "models": {"alpha": 10}})

    def test_unknown_model_bucket(self):
        records = [
            {"timestamp": "2026-03-01T10:00:00Z", "tokens": 4},
            {"timestamp": "2026-03-01T11:00:00Z", "model": "", "tokens": 6},
            {"timestamp": "2026-03-01T12:00:00Z", "model": None, "tokens": 5},
            {"timestamp": "2026-03-01T13:00:00Z", "model": "alpha", "tokens": 2},
        ]
        result = rollup_utc_window(records, "2026-03-01", "2026-03-01")
        self.assertEqual(result["days"][0]["total_tokens"], 17)
        self.assertEqual(result["days"][0]["models"], {"unknown": 15, "alpha": 2})
        self.assertEqual(result["totals"]["models"], {"unknown": 15, "alpha": 2})


if __name__ == "__main__":
    unittest.main()
"#,
        reference_solution: r#"from datetime import date, datetime, timedelta, timezone


def _utc_day(timestamp):
    text = timestamp.strip()
    if text.endswith("Z") or text.endswith("z"):
        text = text[:-1] + "+00:00"
    parsed = datetime.fromisoformat(text)
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=timezone.utc)
    return parsed.astimezone(timezone.utc).date()


def rollup_utc_window(records, start_day, end_day):
    start = date.fromisoformat(start_day)
    end = date.fromisoformat(end_day)
    if start > end:
        return {"days": [], "totals": {"total_tokens": 0, "models": {}}}
    day_order = []
    day_map = {}
    current = start
    while current <= end:
        key = current.isoformat()
        day_order.append(key)
        day_map[key] = {"day": key, "total_tokens": 0, "models": {}}
        current += timedelta(days=1)
    totals_tokens = 0
    totals_models = {}
    for record in records:
        day_key = _utc_day(record["timestamp"]).isoformat()
        if day_key not in day_map:
            continue
        raw_model = record.get("model")
        model = raw_model.strip() if isinstance(raw_model, str) else ""
        if not model:
            model = "unknown"
        tokens = int(record.get("tokens") or 0)
        bucket = day_map[day_key]
        bucket["total_tokens"] += tokens
        bucket["models"][model] = bucket["models"].get(model, 0) + tokens
        totals_tokens += tokens
        totals_models[model] = totals_models.get(model, 0) + tokens
    return {
        "days": [day_map[key] for key in day_order],
        "totals": {"total_tokens": totals_tokens, "models": totals_models},
    }
"#,
        mutants: &[
            (
                "exclusive_end_day",
                r#"from datetime import date, datetime, timedelta, timezone


def _utc_day(timestamp):
    text = timestamp.strip()
    if text.endswith("Z") or text.endswith("z"):
        text = text[:-1] + "+00:00"
    parsed = datetime.fromisoformat(text)
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=timezone.utc)
    return parsed.astimezone(timezone.utc).date()


def rollup_utc_window(records, start_day, end_day):
    start = date.fromisoformat(start_day)
    end = date.fromisoformat(end_day)
    if start > end:
        return {"days": [], "totals": {"total_tokens": 0, "models": {}}}
    day_order = []
    day_map = {}
    current = start
    while current < end:
        key = current.isoformat()
        day_order.append(key)
        day_map[key] = {"day": key, "total_tokens": 0, "models": {}}
        current += timedelta(days=1)
    totals_tokens = 0
    totals_models = {}
    for record in records:
        day_key = _utc_day(record["timestamp"]).isoformat()
        if day_key not in day_map:
            continue
        raw_model = record.get("model")
        model = raw_model.strip() if isinstance(raw_model, str) else ""
        if not model:
            model = "unknown"
        tokens = int(record.get("tokens") or 0)
        bucket = day_map[day_key]
        bucket["total_tokens"] += tokens
        bucket["models"][model] = bucket["models"].get(model, 0) + tokens
        totals_tokens += tokens
        totals_models[model] = totals_models.get(model, 0) + tokens
    return {
        "days": [day_map[key] for key in day_order],
        "totals": {"total_tokens": totals_tokens, "models": totals_models},
    }
"#,
            ),
            (
                "prefix_date_no_utc_conversion",
                r#"from datetime import date, timedelta


def rollup_utc_window(records, start_day, end_day):
    start = date.fromisoformat(start_day)
    end = date.fromisoformat(end_day)
    if start > end:
        return {"days": [], "totals": {"total_tokens": 0, "models": {}}}
    day_order = []
    day_map = {}
    current = start
    while current <= end:
        key = current.isoformat()
        day_order.append(key)
        day_map[key] = {"day": key, "total_tokens": 0, "models": {}}
        current += timedelta(days=1)
    totals_tokens = 0
    totals_models = {}
    for record in records:
        day_key = record["timestamp"][:10]
        if day_key not in day_map:
            continue
        raw_model = record.get("model")
        model = raw_model.strip() if isinstance(raw_model, str) else ""
        if not model:
            model = "unknown"
        tokens = int(record.get("tokens") or 0)
        bucket = day_map[day_key]
        bucket["total_tokens"] += tokens
        bucket["models"][model] = bucket["models"].get(model, 0) + tokens
        totals_tokens += tokens
        totals_models[model] = totals_models.get(model, 0) + tokens
    return {
        "days": [day_map[key] for key in day_order],
        "totals": {"total_tokens": totals_tokens, "models": totals_models},
    }
"#,
            ),
            (
                "drops_unknown_model",
                r#"from datetime import date, datetime, timedelta, timezone


def _utc_day(timestamp):
    text = timestamp.strip()
    if text.endswith("Z") or text.endswith("z"):
        text = text[:-1] + "+00:00"
    parsed = datetime.fromisoformat(text)
    if parsed.tzinfo is None:
        parsed = parsed.replace(tzinfo=timezone.utc)
    return parsed.astimezone(timezone.utc).date()


def rollup_utc_window(records, start_day, end_day):
    start = date.fromisoformat(start_day)
    end = date.fromisoformat(end_day)
    if start > end:
        return {"days": [], "totals": {"total_tokens": 0, "models": {}}}
    day_order = []
    day_map = {}
    current = start
    while current <= end:
        key = current.isoformat()
        day_order.append(key)
        day_map[key] = {"day": key, "total_tokens": 0, "models": {}}
        current += timedelta(days=1)
    totals_tokens = 0
    totals_models = {}
    for record in records:
        day_key = _utc_day(record["timestamp"]).isoformat()
        if day_key not in day_map:
            continue
        raw_model = record.get("model")
        model = raw_model.strip() if isinstance(raw_model, str) else ""
        if not model:
            continue
        tokens = int(record.get("tokens") or 0)
        bucket = day_map[day_key]
        bucket["total_tokens"] += tokens
        bucket["models"][model] = bucket["models"].get(model, 0) + tokens
        totals_tokens += tokens
        totals_models[model] = totals_models.get(model, 0) + tokens
    return {
        "days": [day_map[key] for key in day_order],
        "totals": {"total_tokens": totals_tokens, "models": totals_models},
    }
"#,
            ),
        ],
    },
    PythonExecTaskSpec {
        task_id: "py_test_generation",
        capability: "test_generation",
        title: "Author mutation-killing tests for a sliding-window rate limiter",
        difficulty: "hard",
        summary: "Write unittest tests in test_solution.py that pass the reference normalize_rate_limit implementation and kill three hidden mutants.",
        mode: "test_generation",
        prompt: r#"Write mutation-killing unit tests in `test_solution.py` for `normalize_rate_limit(requests, window_secs, limit)`.

The module under test is `solution.py`, which exports:
`normalize_rate_limit(requests, window_secs, limit)`

Contract:
- `requests` is a list of integer request timestamps in seconds. The list may be empty or unsorted.
- `window_secs` and `limit` are positive integers. If either is `<= 0`, raise `ValueError`.
- Sort timestamps ascending (duplicates are preserved).
- Process timestamps in sorted order with a sliding window. A previously accepted request at time `s` expires for a request at time `t` when `t - s >= window_secs` (the window is half-open, so a request exactly `window_secs` later is allowed). A request is accepted if fewer than `limit` accepted requests remain active; otherwise it is rejected.
- Return a list of `(timestamp, allowed)` tuples sorted by timestamp ascending, where `allowed` is a `bool`. Empty `requests` returns `[]`.
- Use only the Python standard library (`unittest`).

Public examples:
assert normalize_rate_limit([], 10, 2) == []
assert normalize_rate_limit([0, 1, 2], 10, 2) == [(0, True), (1, True), (2, False)]
assert normalize_rate_limit([0, 5, 10], 10, 2) == [(0, True), (5, True), (10, True)]

Write `test_solution.py` with a `unittest.TestCase` class containing at least 2 test methods. The test file must import `normalize_rate_limit` from `solution`. Cover empty input, window boundary behavior, and unsorted input so defective implementations are rejected.

Return only the complete Python source code for `test_solution.py` (in a fenced ```python block or a JSON `{"response": "..."}` field)."#,
        starter_code: r#"import unittest

from solution import normalize_rate_limit


class TestNormalizeRateLimit(unittest.TestCase):
    def test_placeholder(self):
        self.assertEqual(normalize_rate_limit([], 10, 2), [])


if __name__ == "__main__":
    unittest.main()
"#,
        public_tests: r#"assert normalize_rate_limit([], 10, 2) == []
assert normalize_rate_limit([0, 1, 2], 10, 2) == [(0, True), (1, True), (2, False)]
assert normalize_rate_limit([0, 5, 10], 10, 2) == [(0, True), (5, True), (10, True)]
"#,
        // Hidden reference implementation under test; hidden mutants live in the
        // task's `mutants` slice and are persisted in the hidden verification spec.
        hidden_tests: r#"from collections import deque


def normalize_rate_limit(requests, window_secs, limit):
    if window_secs <= 0 or limit <= 0:
        raise ValueError("window_secs and limit must be positive")
    ordered = sorted(int(t) for t in requests)
    accepted = deque()
    result = []
    for timestamp in ordered:
        while accepted and timestamp - accepted[0] >= window_secs:
            accepted.popleft()
        if len(accepted) < limit:
            accepted.append(timestamp)
            result.append((timestamp, True))
        else:
            result.append((timestamp, False))
    return result
"#,
        reference_solution: r#"import unittest

from solution import normalize_rate_limit


class TestNormalizeRateLimit(unittest.TestCase):
    def test_empty_input(self):
        self.assertEqual(normalize_rate_limit([], 10, 2), [])

    def test_window_boundary_expires_at_exact_window(self):
        self.assertEqual(
            normalize_rate_limit([0, 5, 10], 10, 2),
            [(0, True), (5, True), (10, True)],
        )

    def test_unsorted_input_is_sorted(self):
        self.assertEqual(
            normalize_rate_limit([10, 0, 5, 1], 10, 2),
            [(0, True), (1, True), (5, False), (10, True)],
        )


if __name__ == "__main__":
    unittest.main()
"#,
        mutants: &[
            (
                "off_by_one_boundary",
                r#"from collections import deque


def normalize_rate_limit(requests, window_secs, limit):
    if window_secs <= 0 or limit <= 0:
        raise ValueError("window_secs and limit must be positive")
    ordered = sorted(int(t) for t in requests)
    accepted = deque()
    result = []
    for timestamp in ordered:
        while accepted and timestamp - accepted[0] > window_secs:
            accepted.popleft()
        if len(accepted) < limit:
            accepted.append(timestamp)
            result.append((timestamp, True))
        else:
            result.append((timestamp, False))
    return result
"#,
            ),
            (
                "unsorted_timestamps",
                r#"def normalize_rate_limit(requests, window_secs, limit):
    if window_secs <= 0 or limit <= 0:
        raise ValueError("window_secs and limit must be positive")
    accepted = []
    result = []
    for timestamp in requests:
        while accepted and timestamp - accepted[0] >= window_secs:
            accepted.pop(0)
        if len(accepted) < limit:
            accepted.append(timestamp)
            result.append((timestamp, True))
        else:
            result.append((timestamp, False))
    return result
"#,
            ),
            (
                "empty_window_crash",
                r#"from collections import deque


def normalize_rate_limit(requests, window_secs, limit):
    if window_secs <= 0 or limit <= 0:
        raise ValueError("window_secs and limit must be positive")
    ordered = sorted(int(t) for t in requests)
    if ordered[0] is None:
        return []
    accepted = deque()
    result = []
    for timestamp in ordered:
        while accepted and timestamp - accepted[0] >= window_secs:
            accepted.popleft()
        if len(accepted) < limit:
            accepted.append(timestamp)
            result.append((timestamp, True))
        else:
            result.append((timestamp, False))
    return result
"#,
            ),
        ],
    },
];

pub fn catalog() -> &'static [PythonExecTaskSpec] {
    CATALOG
}

pub fn find_task(task_id: &str) -> Option<&'static PythonExecTaskSpec> {
    let trimmed = task_id.trim();
    CATALOG.iter().find(|task| task.task_id == trimmed)
}

pub fn catalog_entries() -> Vec<PythonExecCatalogEntry> {
    let available = python_available();
    CATALOG
        .iter()
        .map(|task| PythonExecCatalogEntry {
            task_id: task.task_id.to_string(),
            capability: task.capability.to_string(),
            title: task.title.to_string(),
            difficulty: task.difficulty.to_string(),
            mode: task.mode.to_string(),
            summary: task.summary.to_string(),
            python_available: available,
        })
        .collect()
}

pub fn build_verification_spec(task: &PythonExecTaskSpec) -> Value {
    let mutants: Vec<Value> = task
        .mutants
        .iter()
        .map(|(name, code)| json!({"name": name, "code": code}))
        .collect();
    if task.mode == "test_generation" {
        json!({
            "mode": "test_generation",
            "task_id": task.task_id,
            "starter_code": task.starter_code,
            "reference_implementation": task.hidden_tests,
            "mutants": mutants,
            "timeout_secs": DEFAULT_TIMEOUT_SECS
        })
    } else {
        json!({
            "mode": "implement",
            "task_id": task.task_id,
            "starter_code": task.starter_code,
            "hidden_tests": task.hidden_tests,
            "mutants": mutants,
            "timeout_secs": DEFAULT_TIMEOUT_SECS
        })
    }
}

// ---------------------------------------------------------------------------
// Candidate extraction
// ---------------------------------------------------------------------------

/// Extract Python source from raw text, a fenced ```python block, or a JSON
/// object containing a string `response` (or `code` / `solution`) field.
pub fn extract_python_code(candidate: &str) -> Option<String> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('{') {
        if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
            if let Some(obj) = value.as_object() {
                for key in ["response", "code", "solution", "test_solution"] {
                    if let Some(text) = obj.get(key).and_then(|v| v.as_str()) {
                        return extract_python_code(text);
                    }
                }
                return None;
            }
        }
    }
    let lines: Vec<&str> = trimmed.lines().collect();
    let mut idx = 0usize;
    let mut fallback: Option<String> = None;
    while idx < lines.len() {
        let line = lines[idx].trim_start();
        if line.starts_with("```") {
            let info = line.trim_start_matches('`').trim().to_ascii_lowercase();
            let mut end = idx + 1;
            while end < lines.len() && !lines[end].trim_start().starts_with("```") {
                end += 1;
            }
            if end > idx + 1 {
                let block = lines[idx + 1..end].join("\n");
                let trimmed_block = block.trim().to_string();
                if !trimmed_block.is_empty() {
                    let is_python_tag = info.contains("python")
                        || info == "py"
                        || info.starts_with("py ")
                        || info.starts_with("py3");
                    if is_python_tag {
                        return Some(trimmed_block);
                    }
                    if fallback.is_none() {
                        fallback = Some(trimmed_block);
                    }
                }
            }
            idx = end.saturating_add(1);
        } else {
            idx += 1;
        }
    }
    if let Some(block) = fallback {
        return Some(block);
    }
    Some(trimmed.to_string())
}

// ---------------------------------------------------------------------------
// Isolated Python execution
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct PythonLauncher {
    program: String,
    prefix_args: Vec<String>,
}

fn record_spawn_and_build_cmd(program: &str, args: &[String]) -> Command {
    let mut cmd = crate::process::command(program);
    cmd.args(args);
    apply_clean_env(&mut cmd);
    cmd
}

fn apply_clean_env(cmd: &mut Command) {
    cmd.env_clear();
    for key in [
        "PATH",
        "SystemRoot",
        "windir",
        "TEMP",
        "TMP",
        "HOME",
        "USERPROFILE",
        "LANG",
        "LC_ALL",
    ] {
        if let Ok(value) = std::env::var(key) {
            cmd.env(key, value);
        }
    }
    cmd.env("PYTHONDONTWRITEBYTECODE", "1")
        .env("PYTHONIOENCODING", "utf-8")
        .env("PYTHONUTF8", "1")
        .env("PYTHONHASHSEED", "0");
}

fn probe_python() -> Option<PythonLauncher> {
    let candidates: [(&str, Vec<String>); 3] = [
        ("python", Vec::new()),
        ("python3", Vec::new()),
        ("py", vec!["-3".to_string()]),
    ];
    for (program, prefix_args) in candidates {
        record_python_spawn();
        let mut args = prefix_args.clone();
        args.push("--version".to_string());
        let mut cmd = record_spawn_and_build_cmd(program, &args);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Ok(output) = cmd.output() {
            if output.status.success() {
                return Some(PythonLauncher {
                    program: program.to_string(),
                    prefix_args,
                });
            }
        }
    }
    None
}

fn detect_python() -> Option<PythonLauncher> {
    PYTHON_LAUNCHER.get_or_init(probe_python).clone()
}

pub fn python_available() -> bool {
    detect_python().is_some()
}

pub struct PythonTempDir {
    path: PathBuf,
}

impl PythonTempDir {
    pub fn new() -> Result<Self> {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let counter = TEMP_COUNTER.fetch_add(1, Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!(
            "palinex-python-exec-{}-{}-{}",
            std::process::id(),
            counter,
            nonce
        ));
        std::fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn write(&self, name: &str, content: &str) -> Result<()> {
        std::fs::write(self.path.join(name), content.as_bytes())?;
        Ok(())
    }
}

impl Drop for PythonTempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct CaptureBuf {
    data: Vec<u8>,
}

impl CaptureBuf {
    fn new() -> Self {
        Self { data: Vec::new() }
    }

    fn push(&mut self, bytes: &[u8]) {
        self.data.extend_from_slice(bytes);
        if self.data.len() > MAX_CAPTURE_BYTES {
            let excess = self.data.len() - MAX_CAPTURE_BYTES;
            self.data.drain(..excess);
        }
    }

    fn as_string(&self) -> String {
        String::from_utf8_lossy(&self.data).to_string()
    }
}

fn spawn_capture_thread<R: Read + Send + 'static>(
    mut reader: R,
    capture: Arc<Mutex<CaptureBuf>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if let Ok(mut guard) = capture.lock() {
                        guard.push(&buf[..n]);
                    }
                }
                Err(_) => break,
            }
        }
    })
}

fn tail_text(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        text.to_string()
    } else {
        text.chars().skip(count - max_chars).collect()
    }
}

fn parse_tests_run(stdout: &str, stderr: &str) -> usize {
    let mut found = 0usize;
    for line in stdout.lines().chain(stderr.lines()) {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Ran ") {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !digits.is_empty() && rest.contains("test") {
                if let Ok(n) = digits.parse::<usize>() {
                    found = n;
                }
            }
        }
    }
    found
}

#[derive(Debug, Clone)]
struct PythonRunOutput {
    exit_code: Option<i32>,
    timed_out: bool,
    stdout: String,
    stderr: String,
    duration_ms: u64,
    tests_run: usize,
}

fn run_unittest_in_dir(
    dir: &Path,
    launcher: &PythonLauncher,
    timeout_secs: u64,
) -> Result<PythonRunOutput> {
    let timeout = Duration::from_secs(timeout_secs.clamp(1, MAX_TIMEOUT_SECS));
    let mut args = launcher.prefix_args.clone();
    args.extend(
        [
            "-I",
            "-B",
            "-m",
            "unittest",
            "discover",
            "-s",
            ".",
            "-p",
            "test_*.py",
            "-v",
        ]
        .iter()
        .map(|s| s.to_string()),
    );
    let mut cmd = record_spawn_and_build_cmd(&launcher.program, &args);
    cmd.current_dir(dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = Instant::now();
    record_python_spawn();
    let mut child = cmd
        .spawn()
        .map_err(|e| anyhow!("failed to spawn {}: {e}", launcher.program))?;
    let stdout_capture = Arc::new(Mutex::new(CaptureBuf::new()));
    let stderr_capture = Arc::new(Mutex::new(CaptureBuf::new()));
    let stdout_handle = child
        .stdout
        .take()
        .map(|out| spawn_capture_thread(out, stdout_capture.clone()));
    let stderr_handle = child
        .stderr
        .take()
        .map(|err| spawn_capture_thread(err, stderr_capture.clone()));
    let mut timed_out = false;
    let exit_status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if started.elapsed() >= timeout {
                    timed_out = true;
                    #[cfg(windows)]
                    {
                        let pid = child.id().to_string();
                        let _ = crate::process::command("taskkill")
                            .args(["/F", "/T", "/PID", &pid])
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .status();
                    }
                    let _ = child.kill();
                    break child.wait().ok();
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break None,
        }
    };
    if let Some(handle) = stdout_handle {
        let _ = handle.join();
    }
    if let Some(handle) = stderr_handle {
        let _ = handle.join();
    }
    let stdout = stdout_capture.lock().unwrap().as_string();
    let stderr = stderr_capture.lock().unwrap().as_string();
    let tests_run = parse_tests_run(&stdout, &stderr);
    let exit_code = exit_status.and_then(|s| s.code());
    Ok(PythonRunOutput {
        exit_code: if timed_out {
            exit_code.or(Some(-1))
        } else {
            exit_code
        },
        timed_out,
        stdout,
        stderr,
        duration_ms: started.elapsed().as_millis() as u64,
        tests_run,
    })
}

// ---------------------------------------------------------------------------
// Spec parsing and verification
// ---------------------------------------------------------------------------

fn spec_mode(spec: &Value) -> &str {
    spec.get("mode").and_then(|v| v.as_str()).unwrap_or("")
}

fn spec_timeout_secs(spec: &Value) -> u64 {
    spec.get("timeout_secs")
        .and_then(|v| v.as_u64())
        .unwrap_or(DEFAULT_TIMEOUT_SECS)
        .clamp(1, MAX_TIMEOUT_SECS)
}

fn parse_mutants(spec: &Value) -> Result<Vec<(String, String)>, String> {
    let Some(arr) = spec.get("mutants").and_then(|v| v.as_array()) else {
        return Err("spec requires a non-empty 'mutants' array".to_string());
    };
    if arr.is_empty() {
        return Err("spec requires a non-empty 'mutants' array".to_string());
    }
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let name = item
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("mutants[{idx}] requires a non-empty name"))?;
        let code = item
            .get("code")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| format!("mutants[{idx}] requires non-empty code"))?;
        out.push((name.to_string(), code.to_string()));
    }
    Ok(out)
}

pub fn python_exec_spec_error(spec: &Value) -> Option<String> {
    if !spec.is_object() {
        return Some("python_exec verification spec must be a JSON object".to_string());
    }
    let mode = spec_mode(spec);
    if mode != "implement" && mode != "test_generation" {
        return Some("python_exec spec.mode must be 'implement' or 'test_generation'".to_string());
    }
    let has_task_id = spec
        .get("task_id")
        .and_then(|v| v.as_str())
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if !has_task_id {
        return Some("python_exec spec requires a non-empty task_id".to_string());
    }
    if let Some(timeout) = spec.get("timeout_secs") {
        match timeout.as_u64() {
            Some(v) if v >= 1 => {}
            _ => {
                return Some("python_exec spec.timeout_secs must be a positive integer".to_string())
            }
        }
    }
    let starter_ok = spec
        .get("starter_code")
        .and_then(|v| v.as_str())
        .map(|s| !s.trim().is_empty())
        .unwrap_or(false);
    if !starter_ok {
        return Some("python_exec spec requires non-empty starter_code".to_string());
    }
    if mode == "implement" {
        let hidden_ok = spec
            .get("hidden_tests")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        if !hidden_ok {
            return Some("python_exec implement spec requires non-empty hidden_tests".to_string());
        }
    } else {
        let ref_impl_ok = spec
            .get("reference_implementation")
            .and_then(|v| v.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        if !ref_impl_ok {
            return Some(
                "python_exec test_generation spec requires non-empty reference_implementation"
                    .to_string(),
            );
        }
    }
    if let Err(err) = parse_mutants(spec) {
        return Some(err);
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn make_details(
    mode: &str,
    execution_mode: &str,
    exit_code: Option<i32>,
    timed_out: bool,
    passed: bool,
    reference_passed: Option<bool>,
    mutants_killed: usize,
    total_mutants: usize,
    tests_run: usize,
    stdout: &str,
    stderr: &str,
    duration_ms: u64,
    infrastructure_error: Option<&str>,
) -> Value {
    json!({
        "mode": mode,
        "execution_mode": execution_mode,
        "exit_code": exit_code,
        "timed_out": timed_out,
        "passed": passed,
        "reference_passed": reference_passed,
        "mutants_killed": mutants_killed,
        "total_mutants": total_mutants,
        "tests_run": tests_run,
        "stdout_tail": tail_text(stdout, TAIL_CHARS),
        "stderr_tail": tail_text(stderr, TAIL_CHARS),
        "duration_ms": duration_ms,
        "infrastructure_error": infrastructure_error,
    })
}

fn outcome(passed: bool, reason: impl Into<String>, details: Value) -> VerificationOutcome {
    VerificationOutcome {
        passed,
        reason: reason.into(),
        details,
    }
}

fn outcome_infra_error(outcome: &VerificationOutcome) -> Option<String> {
    outcome
        .details
        .get("infrastructure_error")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn disabled_outcome(spec: &Value) -> VerificationOutcome {
    let mode = spec_mode(spec);
    let mode = if mode.is_empty() { "implement" } else { mode };
    let reason = "python_exec requires allow_local_exec=true to execute Python tests in an isolated temp directory";
    let details = make_details(
        mode, "disabled", None, false, false, None, 0, 0, 0, "", "", 0, None,
    );
    outcome(false, reason, details)
}

fn implement_run(
    spec: &Value,
    candidate_code: &str,
) -> std::result::Result<PythonRunOutput, String> {
    let hidden_tests = spec
        .get("hidden_tests")
        .and_then(|v| v.as_str())
        .ok_or_else(|| "python_exec implement spec requires hidden_tests".to_string())?;
    let launcher = detect_python().ok_or_else(|| {
        "no Python interpreter available (tried python, python3, py -3)".to_string()
    })?;
    let dir = PythonTempDir::new().map_err(|e| format!("failed to create temp dir: {e}"))?;
    dir.write("solution.py", candidate_code)
        .map_err(|e| format!("failed to write solution.py: {e}"))?;
    dir.write("test_hidden.py", hidden_tests)
        .map_err(|e| format!("failed to write test_hidden.py: {e}"))?;
    let timeout = spec_timeout_secs(spec);
    run_unittest_in_dir(dir.path(), &launcher, timeout)
        .map_err(|e| format!("failed to run Python tests: {e}"))
}

fn verify_implement(spec: &Value, candidate_code: &str) -> VerificationOutcome {
    match implement_run(spec, candidate_code) {
        Ok(run) => {
            let passed = !run.timed_out && run.exit_code == Some(0) && run.tests_run > 0;
            let reason = if passed {
                format!("candidate passed {} hidden Python tests", run.tests_run)
            } else if run.timed_out {
                format!(
                    "candidate tests timed out after {}s",
                    spec_timeout_secs(spec)
                )
            } else if run.exit_code == Some(0) {
                "no Python tests were executed".to_string()
            } else {
                format!(
                    "candidate failed hidden Python tests (exit code {:?})",
                    run.exit_code
                )
            };
            let details = make_details(
                "implement",
                "local_tempdir_isolated",
                run.exit_code,
                run.timed_out,
                passed,
                None,
                0,
                0,
                run.tests_run,
                &run.stdout,
                &run.stderr,
                run.duration_ms,
                None,
            );
            outcome(passed, reason, details)
        }
        Err(err) => {
            let details = make_details(
                "implement",
                "local_tempdir_isolated",
                None,
                false,
                false,
                None,
                0,
                0,
                0,
                "",
                "",
                0,
                Some(&err),
            );
            outcome(
                false,
                format!("python_exec infrastructure error: {err}"),
                details,
            )
        }
    }
}

#[derive(Debug, Clone)]
struct MutantRunResult {
    name: String,
    killed: bool,
    exit_code: Option<i32>,
    timed_out: bool,
    tests_run: usize,
}

#[derive(Debug, Clone)]
struct TestGenerationEval {
    reference_exit_code: Option<i32>,
    reference_timed_out: bool,
    reference_tests_run: usize,
    reference_passed: bool,
    reference_stdout: String,
    reference_stderr: String,
    mutants_killed: usize,
    total_mutants: usize,
    mutant_runs: Vec<MutantRunResult>,
    duration_ms: u64,
}

fn evaluate_test_generation_internal(
    spec: &Value,
    test_code: &str,
) -> std::result::Result<TestGenerationEval, String> {
    let reference_impl = spec
        .get("reference_implementation")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| {
            "python_exec test_generation spec requires reference_implementation".to_string()
        })?;
    let mutants = parse_mutants(spec)?;
    let total_mutants = mutants.len();
    let launcher = detect_python().ok_or_else(|| {
        "no Python interpreter available (tried python, python3, py -3)".to_string()
    })?;
    let timeout = spec_timeout_secs(spec);

    let ref_run = {
        let dir = PythonTempDir::new().map_err(|e| format!("failed to create temp dir: {e}"))?;
        dir.write("test_solution.py", test_code)
            .map_err(|e| format!("failed to write test_solution.py: {e}"))?;
        dir.write("solution.py", reference_impl)
            .map_err(|e| format!("failed to write solution.py: {e}"))?;
        run_unittest_in_dir(dir.path(), &launcher, timeout)
            .map_err(|e| format!("failed to run Python tests: {e}"))?
    };
    let reference_passed =
        !ref_run.timed_out && ref_run.exit_code == Some(0) && ref_run.tests_run >= 2;
    let mut total_duration = ref_run.duration_ms;
    let mut mutant_runs = Vec::new();
    let mut mutants_killed = 0usize;
    if reference_passed {
        for (name, code) in &mutants {
            let dir = PythonTempDir::new()
                .map_err(|e| format!("failed to create temp dir for mutant {name}: {e}"))?;
            dir.write("test_solution.py", test_code)
                .map_err(|e| format!("failed to write test_solution.py: {e}"))?;
            dir.write("solution.py", code)
                .map_err(|e| format!("failed to write mutant {name}: {e}"))?;
            let run = run_unittest_in_dir(dir.path(), &launcher, timeout)
                .map_err(|e| format!("failed to run Python tests for mutant {name}: {e}"))?;
            let killed = run.timed_out || run.exit_code != Some(0);
            if killed {
                mutants_killed += 1;
            }
            total_duration += run.duration_ms;
            mutant_runs.push(MutantRunResult {
                name: name.clone(),
                killed,
                exit_code: run.exit_code,
                timed_out: run.timed_out,
                tests_run: run.tests_run,
            });
        }
    }
    Ok(TestGenerationEval {
        reference_exit_code: ref_run.exit_code,
        reference_timed_out: ref_run.timed_out,
        reference_tests_run: ref_run.tests_run,
        reference_passed,
        reference_stdout: ref_run.stdout,
        reference_stderr: ref_run.stderr,
        mutants_killed,
        total_mutants,
        mutant_runs,
        duration_ms: total_duration,
    })
}

fn test_generation_outcome_from_eval(eval: &TestGenerationEval) -> VerificationOutcome {
    let passed = eval.reference_passed
        && eval.total_mutants > 0
        && eval.mutants_killed == eval.total_mutants;
    let reason = if passed {
        format!(
            "candidate tests passed reference implementation and killed {}/{} mutants",
            eval.mutants_killed, eval.total_mutants
        )
    } else if eval.reference_timed_out {
        "candidate tests timed out against reference implementation".to_string()
    } else if !eval.reference_passed && eval.reference_exit_code == Some(0) {
        format!(
            "candidate test suite executed fewer than 2 tests against reference implementation (ran {})",
            eval.reference_tests_run
        )
    } else if !eval.reference_passed {
        format!(
            "candidate tests failed against reference implementation (exit code {:?})",
            eval.reference_exit_code
        )
    } else {
        format!(
            "candidate tests killed {}/{} mutants",
            eval.mutants_killed, eval.total_mutants
        )
    };
    let mut details = make_details(
        "test_generation",
        "local_tempdir_isolated",
        eval.reference_exit_code,
        eval.reference_timed_out,
        passed,
        Some(eval.reference_passed),
        eval.mutants_killed,
        eval.total_mutants,
        eval.reference_tests_run,
        &eval.reference_stdout,
        &eval.reference_stderr,
        eval.duration_ms,
        None,
    );
    let mutant_details: Vec<Value> = eval
        .mutant_runs
        .iter()
        .map(|m| {
            json!({
                "name": m.name,
                "killed": m.killed,
                "exit_code": m.exit_code,
                "timed_out": m.timed_out,
                "tests_run": m.tests_run,
            })
        })
        .collect();
    details["mutant_results"] = Value::Array(mutant_details);
    outcome(passed, reason, details)
}

fn verify_test_generation(spec: &Value, candidate_code: &str) -> VerificationOutcome {
    match evaluate_test_generation_internal(spec, candidate_code) {
        Ok(eval) => test_generation_outcome_from_eval(&eval),
        Err(err) => {
            let details = make_details(
                "test_generation",
                "local_tempdir_isolated",
                None,
                false,
                false,
                None,
                0,
                0,
                0,
                "",
                "",
                0,
                Some(&err),
            );
            outcome(
                false,
                format!("python_exec infrastructure error: {err}"),
                details,
            )
        }
    }
}

pub fn verify_python_exec(
    spec: &Value,
    _reference_solution: Option<&str>,
    candidate: &str,
    allow_local_exec: bool,
) -> VerificationOutcome {
    let mode = spec_mode(spec);
    let mode = if mode.is_empty() { "implement" } else { mode };
    if !allow_local_exec {
        return disabled_outcome(spec);
    }
    if let Some(err) = python_exec_spec_error(spec) {
        let details = make_details(
            mode,
            "local_tempdir_isolated",
            None,
            false,
            false,
            None,
            0,
            0,
            0,
            "",
            "",
            0,
            Some(&err),
        );
        return outcome(false, format!("python_exec spec error: {err}"), details);
    }
    let Some(code) = extract_python_code(candidate) else {
        let details = make_details(
            mode,
            "local_tempdir_isolated",
            None,
            false,
            false,
            None,
            0,
            0,
            0,
            "",
            "",
            0,
            None,
        );
        return outcome(false, "no Python code found in candidate", details);
    };
    if mode == "test_generation" {
        verify_test_generation(spec, &code)
    } else {
        verify_implement(spec, &code)
    }
}

#[allow(dead_code)]
pub fn verify_python_exec_spec(
    spec: &Value,
    candidate: &str,
    allow_local_exec: bool,
) -> VerificationOutcome {
    verify_python_exec(spec, None, candidate, allow_local_exec)
}

// ---------------------------------------------------------------------------
// Self-verification gate
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct MutantCheck {
    pub name: String,
    pub failed_as_expected: bool,
    #[allow(dead_code)]
    pub reason: String,
}

#[derive(Debug, Clone)]
pub struct PythonExecSelfCheck {
    pub reference: VerificationOutcome,
    pub starter: VerificationOutcome,
    pub mutants: Vec<MutantCheck>,
    pub infrastructure_error: Option<String>,
}

fn infrastructure_failure_outcome(mode: &str, err: &str) -> VerificationOutcome {
    let details = make_details(
        mode,
        "local_tempdir_isolated",
        None,
        false,
        false,
        None,
        0,
        0,
        0,
        "",
        "",
        0,
        Some(err),
    );
    outcome(
        false,
        format!("python_exec infrastructure error: {err}"),
        details,
    )
}

/// Run the reference-passes, starter-fails, and every-mutant-fails self-check.
pub fn run_python_exec_self_check(
    spec: &Value,
    reference_solution: &str,
    starter_code: &str,
) -> PythonExecSelfCheck {
    let mode = spec_mode(spec);
    if let Some(err) = python_exec_spec_error(spec) {
        let reference = infrastructure_failure_outcome(mode, &err);
        let starter = infrastructure_failure_outcome(mode, &err);
        let mutants = parse_mutants(spec)
            .unwrap_or_default()
            .into_iter()
            .map(|(name, _)| MutantCheck {
                name,
                failed_as_expected: false,
                reason: format!("python_exec spec error: {err}"),
            })
            .collect();
        return PythonExecSelfCheck {
            reference,
            starter,
            mutants,
            infrastructure_error: Some(err),
        };
    }
    let mut infra: Option<String> = None;
    if mode == "test_generation" {
        match evaluate_test_generation_internal(spec, reference_solution) {
            Ok(eval) => {
                let reference = test_generation_outcome_from_eval(&eval);
                let starter = verify_python_exec(spec, None, starter_code, true);
                if let Some(err) = outcome_infra_error(&starter) {
                    infra.get_or_insert(err);
                }
                let mutants = eval
                    .mutant_runs
                    .iter()
                    .map(|m| MutantCheck {
                        name: m.name.clone(),
                        failed_as_expected: m.killed,
                        reason: if m.killed {
                            format!(
                                "mutant killed (exit code {:?}, timed_out={})",
                                m.exit_code, m.timed_out
                            )
                        } else {
                            "mutant survived the reference test suite".to_string()
                        },
                    })
                    .collect();
                PythonExecSelfCheck {
                    reference,
                    starter,
                    mutants,
                    infrastructure_error: infra,
                }
            }
            Err(err) => {
                let reference = infrastructure_failure_outcome("test_generation", &err);
                let starter = infrastructure_failure_outcome("test_generation", &err);
                let mutants = parse_mutants(spec)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|(name, _)| MutantCheck {
                        name,
                        failed_as_expected: false,
                        reason: format!("python_exec infrastructure error: {err}"),
                    })
                    .collect();
                PythonExecSelfCheck {
                    reference,
                    starter,
                    mutants,
                    infrastructure_error: Some(err),
                }
            }
        }
    } else {
        let reference = verify_python_exec(spec, None, reference_solution, true);
        let starter = verify_python_exec(spec, None, starter_code, true);
        if let Some(err) = outcome_infra_error(&reference) {
            infra.get_or_insert(err);
        }
        if let Some(err) = outcome_infra_error(&starter) {
            infra.get_or_insert(err);
        }
        let mut mutants = Vec::new();
        for (name, code) in parse_mutants(spec).unwrap_or_default() {
            let mutant_outcome = verify_python_exec(spec, None, &code, true);
            if let Some(err) = outcome_infra_error(&mutant_outcome) {
                infra.get_or_insert(err.clone());
            }
            let failed_as_expected =
                !mutant_outcome.passed && outcome_infra_error(&mutant_outcome).is_none();
            mutants.push(MutantCheck {
                name,
                failed_as_expected,
                reason: mutant_outcome.reason,
            });
        }
        PythonExecSelfCheck {
            reference,
            starter,
            mutants,
            infrastructure_error: infra,
        }
    }
}

// ---------------------------------------------------------------------------
// Benchmark generation and persistence
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct GeneratePythonExecRequest {
    pub name: Option<String>,
    pub task_ids: Option<Vec<String>>,
    pub verify_now: Option<bool>,
}

pub fn generate_python_exec_benchmark(
    conn: &Connection,
    req: &GeneratePythonExecRequest,
) -> Result<BenchmarkDetail> {
    let selected: Vec<&'static PythonExecTaskSpec> = match req.task_ids.as_ref() {
        Some(ids) if !ids.is_empty() => {
            let mut out: Vec<&'static PythonExecTaskSpec> = Vec::new();
            for id in ids {
                let spec =
                    find_task(id).ok_or_else(|| anyhow!("unknown python_exec task_id: {id}"))?;
                if !out.iter().any(|t| t.task_id == spec.task_id) {
                    out.push(spec);
                }
            }
            out
        }
        _ => catalog().iter().collect(),
    };
    let name = req
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Python Executable Capability Benchmark");
    let description = "Executable Python stdlib capability benchmark (capability_executable); separate from structured JSON reasoning suites.";
    let now = now_rfc3339();
    conn.execute(
        "INSERT INTO benchmarks (name, description, version, origin, language, created_at, updated_at)
         VALUES (?1, ?2, '1', 'python_exec', 'Python', ?3, ?3)",
        params![name, description, now],
    )?;
    let benchmark_id = conn.last_insert_rowid();
    for task in &selected {
        let spec_json = build_verification_spec(task).to_string();
        let constraints = vec![
            "Return only Python source code in a fenced ```python block or JSON response field."
                .to_string(),
            "Use only the Python standard library.".to_string(),
        ];
        let constraints_json =
            serde_json::to_string(&constraints).unwrap_or_else(|_| "[]".to_string());
        conn.execute(
            "INSERT INTO benchmark_tasks (
                benchmark_id, title, category, difficulty, origin, source_session_id,
                prompt, starter_code, constraints_json, verification_type,
                verification_spec_json, reference_solution, validation_status,
                validation_report_json, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'synthetic', NULL, ?5, ?6, ?7, 'python_exec', ?8, ?9, 'draft', '{}', ?10)",
            params![
                benchmark_id,
                task.title,
                task.capability,
                task.difficulty,
                task.prompt,
                task.starter_code,
                constraints_json,
                spec_json,
                task.reference_solution,
                now
            ],
        )?;
    }
    let should_verify = req.verify_now.unwrap_or_else(python_available);
    if should_verify && python_available() {
        let tasks = get_full_tasks(conn, benchmark_id)?;
        for task in &tasks {
            let report = validate_task_with_options(task, true);
            let status = if report.passed { "validated" } else { "draft" };
            let report_json = serde_json::to_string(&report).unwrap_or_else(|_| "{}".to_string());
            conn.execute(
                "UPDATE benchmark_tasks SET validation_status = ?1, validation_report_json = ?2 WHERE id = ?3",
                params![status, report_json, task.id],
            )?;
        }
    }
    get_benchmark_detail(conn, benchmark_id)?
        .ok_or_else(|| anyhow!("python_exec benchmark disappeared after creation"))
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn test_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("../../migrations/001_initial.sql"))
            .unwrap();
        conn.execute_batch(include_str!("../../migrations/007_benchmarks_arena.sql"))
            .unwrap();
        conn
    }

    #[test]
    fn extracts_python_from_raw_fenced_and_json() {
        let raw = "def f():\n    return 1\n";
        assert_eq!(extract_python_code(raw).as_deref(), Some(raw.trim()));
        let fenced = "Here is the code:\n```python\ndef f():\n    return 1\n```\nDone.";
        assert_eq!(
            extract_python_code(fenced).as_deref(),
            Some("def f():\n    return 1")
        );
        let json_resp =
            serde_json::json!({"response": "```python\ndef f():\n    return 1\n```"}).to_string();
        assert_eq!(
            extract_python_code(&json_resp).as_deref(),
            Some("def f():\n    return 1")
        );
        assert!(extract_python_code("   ").is_none());
    }

    #[test]
    fn all_catalog_tasks_self_verify() {
        if !python_available() {
            eprintln!("skipping python_exec self-verification: no Python interpreter available");
            return;
        }
        assert_eq!(catalog().len(), 5);
        for task in catalog() {
            let spec = build_verification_spec(task);
            let check =
                run_python_exec_self_check(&spec, task.reference_solution, task.starter_code);
            assert!(
                check.infrastructure_error.is_none(),
                "task {} infrastructure error: {:?}",
                task.task_id,
                check.infrastructure_error
            );
            assert!(
                check.reference.passed,
                "task {} reference failed: {} details={}",
                task.task_id, check.reference.reason, check.reference.details
            );
            assert!(
                !check.starter.passed,
                "task {} starter unexpectedly passed: {} details={}",
                task.task_id, check.starter.reason, check.starter.details
            );
            assert!(
                !check.mutants.is_empty(),
                "task {} has no mutants",
                task.task_id
            );
            for mutant in &check.mutants {
                assert!(
                    mutant.failed_as_expected,
                    "task {} mutant {} did not fail as expected: {}",
                    task.task_id, mutant.name, mutant.reason
                );
            }
            if task.mode == "test_generation" {
                assert_eq!(task.mutants.len(), 3);
                assert_eq!(check.mutants.len(), 3);
                assert_eq!(
                    check.reference.details["reference_passed"].as_bool(),
                    Some(true)
                );
                assert_eq!(check.reference.details["mutants_killed"].as_u64(), Some(3));
                assert_eq!(check.reference.details["total_mutants"].as_u64(), Some(3));
            }
        }
    }

    #[test]
    fn allow_local_exec_false_refuses_without_spawning() {
        let task = find_task("py_func_impl").unwrap();
        let spec = build_verification_spec(task);
        let before = thread_python_spawn_count();
        let outcome = verify_python_exec_spec(&spec, task.reference_solution, false);
        let after = thread_python_spawn_count();
        assert!(!outcome.passed);
        assert!(
            outcome.reason.contains("allow_local_exec=true"),
            "reason: {}",
            outcome.reason
        );
        assert_eq!(outcome.details["execution_mode"], "disabled");
        assert_eq!(
            before, after,
            "no Python subprocess may be spawned when allow_local_exec=false"
        );

        let tg = find_task("py_test_generation").unwrap();
        let spec2 = build_verification_spec(tg);
        let before2 = thread_python_spawn_count();
        let outcome2 = verify_python_exec_spec(&spec2, tg.reference_solution, false);
        let after2 = thread_python_spawn_count();
        assert!(!outcome2.passed);
        assert!(outcome2.reason.contains("allow_local_exec=true"));
        assert_eq!(outcome2.details["execution_mode"], "disabled");
        assert_eq!(
            before2, after2,
            "no Python subprocess may be spawned when allow_local_exec=false"
        );
    }

    #[test]
    fn prompts_and_starter_code_have_no_bug_giveaways() {
        for task in catalog() {
            let prompt_lower = task.prompt.to_lowercase();
            let starter_lower = task.starter_code.to_lowercase();
            assert!(
                !prompt_lower.contains("# bug"),
                "{} prompt contains # BUG",
                task.task_id
            );
            assert!(
                !prompt_lower.contains("bug:"),
                "{} prompt contains BUG:",
                task.task_id
            );
            assert!(
                !starter_lower.contains("# bug"),
                "{} starter contains # BUG",
                task.task_id
            );
            assert!(
                !starter_lower.contains("bug:"),
                "{} starter contains BUG:",
                task.task_id
            );
            assert!(!prompt_lower.contains("hidden_test"));
            assert!(!prompt_lower.contains("reference_solution"));
            assert!(!prompt_lower.contains("verification_spec_json"));
            assert!(!prompt_lower.contains("must_not_match"));
            assert!(!task.prompt.contains(task.hidden_tests.trim()));
        }
    }

    #[test]
    fn structural_only_python_exec_validation_cannot_be_validated() {
        let task = find_task("py_func_impl").unwrap();
        let spec = build_verification_spec(task).to_string();
        let report = crate::benchmarks::verifiers::validate_task_parts_with_options(
            task.prompt,
            Some(task.starter_code),
            "python_exec",
            &spec,
            Some(task.reference_solution),
            false,
        );
        assert!(!report.passed);
        assert_eq!(report.validation_status, "failed_validation");
        let proof = report
            .checks
            .iter()
            .find(|c| c.name == "execution_proof")
            .expect("execution_proof check must be present");
        assert!(!proof.passed);
        assert!(proof.details.contains("structural-only"));
    }

    #[test]
    fn timeout_kills_infinite_loop_and_tempdir_guard_cleans_up() {
        let guard_path = {
            let dir = PythonTempDir::new().unwrap();
            let path = dir.path().to_path_buf();
            dir.write("solution.py", "x = 1\n").unwrap();
            assert!(path.exists());
            path
        };
        assert!(
            !guard_path.exists(),
            "temp dir must be removed when the RAII guard drops"
        );

        if !python_available() {
            eprintln!("skipping timeout test: no Python interpreter available");
            return;
        }
        let spec = json!({
            "mode": "implement",
            "task_id": "timeout_probe",
            "starter_code": "def f():\n    return 0\n",
            "hidden_tests": "import unittest\nfrom solution import f\n\nclass T(unittest.TestCase):\n    def test_f(self):\n        self.assertEqual(f(), 1)\n",
            "mutants": [{"name": "m1", "code": "def f():\n    return 0\n"}],
            "timeout_secs": 1
        });
        let started = Instant::now();
        let outcome = verify_python_exec_spec(&spec, "while True:\n    pass\n", true);
        let elapsed = started.elapsed();
        assert!(!outcome.passed);
        assert_eq!(
            outcome.details["timed_out"], true,
            "details: {}",
            outcome.details
        );
        assert!(
            outcome.reason.contains("timed out"),
            "reason: {}",
            outcome.reason
        );
        assert!(
            elapsed < Duration::from_secs(10),
            "timeout took too long: {:?}",
            elapsed
        );
    }

    #[test]
    fn generate_python_exec_benchmark_persists_all_tasks() {
        let conn = test_db();
        let req = GeneratePythonExecRequest {
            name: Some("Python Exec Test".to_string()),
            task_ids: None,
            verify_now: Some(false),
        };
        let detail = generate_python_exec_benchmark(&conn, &req).unwrap();
        assert_eq!(detail.benchmark.origin, "python_exec");
        assert_eq!(detail.benchmark.language.as_deref(), Some("Python"));
        assert!(detail
            .benchmark
            .description
            .as_deref()
            .unwrap_or("")
            .contains("capability_executable"));
        assert_eq!(detail.tasks.len(), 5);
        assert_eq!(detail.hidden_tests.len(), 5);
        assert_eq!(detail.benchmark.task_count, 5);
        let categories: Vec<String> = detail
            .tasks
            .iter()
            .filter_map(|t| t.category.clone())
            .collect();
        for expected in [
            "function_implementation",
            "bug_repair",
            "regression_preservation",
            "data_transformation",
            "test_generation",
        ] {
            assert!(
                categories.iter().any(|c| c == expected),
                "missing capability {expected}"
            );
        }
        for hidden in &detail.hidden_tests {
            assert_eq!(hidden.verification_type, "python_exec");
            let spec: Value = serde_json::from_str(&hidden.verification_spec_json).unwrap();
            assert!(spec["task_id"].is_string());
            assert!(spec["mode"].is_string());
        }
        for task in &detail.tasks {
            assert_eq!(task.validation_status, "draft");
        }
        let err = generate_python_exec_benchmark(
            &conn,
            &GeneratePythonExecRequest {
                name: None,
                task_ids: Some(vec!["does_not_exist".to_string()]),
                verify_now: Some(false),
            },
        )
        .unwrap_err();
        assert!(err.to_string().contains("unknown python_exec task_id"));
    }

    #[test]
    fn the_hard_set_imports_as_drafts_and_its_references_pass() {
        let conn = test_db();
        let file = include_str!("../../ui/hard-python-tests.json");
        let detail = super::super::builder::import_benchmark(&conn, file, Some("json")).unwrap();
        assert_eq!(detail.tasks.len(), 6);
        // Importing a file must not run the code in it.
        assert!(detail
            .tasks
            .iter()
            .all(|t| t.validation_status != "validated"));
        if python_available() {
            for task in get_full_tasks(&conn, detail.benchmark.id).unwrap() {
                let report = validate_task_with_options(&task, true);
                assert!(report.passed, "{}: {report:?}", task.title);
            }
        }
    }

    #[test]
    fn generate_python_exec_benchmark_verifies_when_requested() {
        if !python_available() {
            eprintln!("skipping verified generation test: no Python interpreter available");
            return;
        }
        let conn = test_db();
        let detail = generate_python_exec_benchmark(
            &conn,
            &GeneratePythonExecRequest {
                name: Some("Verified Python Exec".to_string()),
                task_ids: Some(vec!["py_func_impl".to_string()]),
                verify_now: Some(true),
            },
        )
        .unwrap();
        assert_eq!(detail.tasks.len(), 1);
        assert_eq!(detail.tasks[0].validation_status, "validated");
    }
}
